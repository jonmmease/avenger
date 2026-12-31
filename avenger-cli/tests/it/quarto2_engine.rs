//! `avenger quarto2-engine` on copies of avenger-sql-project's fixture project: the cells of a
//! document's text as q2 passes it, their outputs, their options, the policy of errors, a document
//! without a manifest, the color schemes of a document's themes, interactive charts, and the
//! protocol.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use flate2::{write::GzEncoder, Compression};
use serde_json::{json, Value};

use crate::common;
use common::project;

/// Tiny valid stub runtime files so `quarto2_engine` tests do not need a built Wasm runtime.
fn stub_runtime_dir() -> &'static Path {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let gzip = |bytes: &[u8]| {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(bytes).unwrap();
            encoder.finish().unwrap()
        };
        std::fs::write(
            dir.path().join("avenger_chart_web.js"),
            b"export default async function () {};\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("avenger_chart_web_bg.wasm.gz"),
            gzip(b"avenger-chart-web-stub"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("avenger_query_web.js"),
            b"export default async function () {};\n// query\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("avenger_query_web_bg.wasm.gz"),
            gzip(b"avenger-query-web-stub"),
        )
        .unwrap();
        dir
    })
    .path()
}

/// The exit status and the response of `avenger quarto2-engine` to `request`.
fn engine(request: &Value) -> (i32, Value) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_avenger"));
    command
        .arg("quarto2-engine")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if std::env::var_os("AVENGER_QUARTO2_RUNTIME_DIR").is_none() {
        command.env("AVENGER_QUARTO2_RUNTIME_DIR", stub_runtime_dir());
    }
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(request.to_string().as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    // The response is the only thing on standard output.
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    (
        output.status.code().unwrap(),
        serde_json::from_str(&stdout).unwrap(),
    )
}

/// A request of the document at `document` with the text `text`.
fn request(document: &Path, text: &str) -> Value {
    json!({
        "protocol": 2,
        "document": document,
        "text": text,
        "image": {"format": "svg", "scale": 1.0},
        "colorSchemes": ["light"],
        "error": false,
    })
}

/// The kinds of the outputs of each cell of `response`, as its number, the line of its fence, and
/// the output types.
fn kinds(response: &Value) -> Vec<(u64, u64, Vec<String>)> {
    (response["cells"].as_array().unwrap().iter())
        .map(|cell| {
            let outputs = (cell["outputs"].as_array().unwrap().iter())
                .map(|output| output["output_type"].as_str().unwrap().to_string())
                .collect();
            (
                cell["number"].as_u64().unwrap(),
                cell["line"].as_u64().unwrap(),
                outputs,
            )
        })
        .collect()
}

/// A document as q2 passes it to the engine, with front matter: a table of cell 1 that cells 2
/// and 4 read, a cell that `eval: false` keeps from running, and a chart sized by its options.
const TEXT: &str = "---\ntitle: Report\n---\n\n```{avenger-sql}\nIMPORT MODULE summaries.*; CREATE TABLE t AS (FROM heavy_by_origin)\n```\n\n```{avenger-sql}\nFROM t |> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n```\n\n```{avenger-sql}\n#| eval: false\nFROM nope\n```\n\n```{avenger-sql}\n#| fig-width: 3\n#| fig-height: 2\nFROM t |> AGGREGATE mark_line(x => Origin, y => cars) AS chart\n```\n";

#[test]
fn the_cells_of_a_document_draw_their_values_as_one_script() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    // The file on disk differs from the text that q2 passes: the cells are the text's.
    std::fs::write(root.join("reports/overview.av.qmd"), "# Report\n").unwrap();
    let (status, response) = engine(&request(&root.join("reports/overview.av.qmd"), TEXT));
    assert_eq!(status, 0, "{response}");
    let svg = vec!["display_data".to_string()];
    assert_eq!(
        kinds(&response),
        [
            (1, 5, vec![]),
            (2, 9, svg.clone()),
            (3, 13, vec![]),
            (4, 18, svg),
        ]
    );
    // A cell's `fig-width` and `fig-height` size its chart, at 96 pixels to the inch.
    let sized = response["cells"][3]["outputs"][0]["data"]["image/svg+xml"]
        .as_str()
        .unwrap();
    assert!(
        sized.contains("width=\"288\"") && sized.contains("height=\"192\""),
        "{}",
        &sized[..200]
    );
}

#[test]
fn a_failing_cell_fails_the_request_unless_its_error_is_its_output() {
    let (_directory, root) = project();
    let document = root.join("report.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text =
        "```{avenger-sql}\nIMPORT MODULE summaries.*; FROM heavy_by_origin |> SELECT nope\n```\n";
    let (status, response) = engine(&request(&document, text));
    assert_eq!(status, 1);
    let error = response["error"].as_str().unwrap();
    assert!(
        error.contains("report.av.qmd:2:59: error: Unrecognized name: nope"),
        "{error}"
    );
    // With `error: true`, of the cell or of the request, the error is the cell's output.
    let shown = text.replace("```{avenger-sql}\n", "```{avenger-sql}\n#| error: true\n");
    let (status, response) = engine(&request(&document, &shown));
    assert_eq!(status, 0, "{response}");
    let output = &response["cells"][0]["outputs"][0];
    assert_eq!(output["output_type"], "error");
    assert_eq!(output["ename"], "avenger");
    assert_eq!(output["evalue"], "Unrecognized name: nope");
    let mut allowed = request(&document, text);
    allowed["error"] = json!(true);
    let (status, response) = engine(&allowed);
    assert_eq!(status, 0, "{response}");
    assert_eq!(response["cells"][0]["outputs"][0]["output_type"], "error");
}

#[test]
fn a_document_requires_a_manifest() {
    let directory = tempfile::tempdir().unwrap();
    let ordinary = directory.path().join("ordinary.qmd");
    std::fs::write(&ordinary, "").unwrap();
    let (_, response) = engine(&request(&ordinary, ""));
    assert!(
        response["error"]
            .as_str()
            .is_some_and(|e| e.contains(".av.qmd")),
        "{response}"
    );
    let document = directory.path().join("alone.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\nCREATE TABLE t AS (FROM UNNEST([1, 2, 3]) AS a)\n```\n\n```{avenger-sql}\nFROM t |> AGGREGATE mark_bar(x => a, y => a) AS chart\n```\n";
    let (status, response) = engine(&request(&document, text));
    assert!(
        response["error"]
            .as_str()
            .is_some_and(|e| e.contains("avenger.toml")),
        "{status}: {response}"
    );
    std::fs::write(directory.path().join("avenger.toml"), "").unwrap();
    let (status, response) = engine(&request(&document, text));
    assert_eq!(status, 0, "{response}");
    assert_eq!(
        kinds(&response),
        [(1, 1, vec![]), (2, 5, vec!["display_data".to_string()])]
    );
}

#[test]
fn a_result_of_rows_draws_as_a_table() {
    let (_directory, root) = project();
    let document = root.join("report.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\nIMPORT MODULE summaries.*; FROM heavy_by_origin |> IF TRUE THEN (|> SELECT Origin, cars) ELSE (|> SELECT missing) |> CASE WHEN cars > 0 THEN (|> SELECT 'included' AS Origin, cars) ELSE (|> WHERE FALSE) END\n```\n";
    let (status, response) = engine(&request(&document, text));
    assert_eq!(status, 0, "{response}");
    let svg = response["cells"][0]["outputs"][0]["data"]["image/svg+xml"]
        .as_str()
        .unwrap();
    assert!(
        svg.contains("Origin") && svg.contains("included"),
        "{}",
        &svg[..200]
    );
}

/// The SVG of the output `output` of the cell `cell` of `response`.
fn svg_of(response: &Value, cell: usize, output: usize) -> &str {
    response["cells"][cell]["outputs"][output]["data"]["image/svg+xml"]
        .as_str()
        .unwrap()
}

#[test]
fn a_document_of_two_color_schemes_draws_each_chart_in_both() {
    let (_directory, root) = project();
    let document = root.join("report.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\nIMPORT MODULE summaries.*; FROM heavy_by_origin |> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n```\n\n```{avenger-sql}\n#| error: true\nFROM heavy_by_origin |> SELECT nope\n```\n";
    let mut both = request(&document, text);
    both["colorSchemes"] = json!(["dark", "light"]);
    let (status, response) = engine(&both);
    assert_eq!(status, 0, "{response}");
    // An image of each scheme, in the request's order, whose class shows it in its scheme.
    let outputs = response["cells"][0]["outputs"].as_array().unwrap();
    let classes: Vec<&Value> = (outputs.iter())
        .map(|output| &output["metadata"]["quarto_attrs"]["classes"])
        .collect();
    assert_eq!(
        classes,
        [&json!(["dark-content"]), &json!(["light-content"])]
    );
    // The dark image differs from the light one, and neither fills its background, the scheme's
    // `env(background)`, which the page shows through.
    let (dark, light) = (svg_of(&response, 0, 0), svg_of(&response, 0, 1));
    assert_ne!(dark, light);
    assert!(!dark.contains(r##"fill="#1e1e1e""##), "{dark}");
    assert!(!light.contains(r##"fill="#ffffff""##), "{light}");
    // An error is one output, of no scheme.
    assert_eq!(kinds(&response)[1].2, ["error"]);
    // One scheme draws one image, untagged, on the scheme's background.
    let (_, response) = engine(&request(&document, text));
    let outputs = response["cells"][0]["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 1);
    assert!(outputs[0]["metadata"].get("quarto_attrs").is_none());
    assert!(svg_of(&response, 0, 0).contains(r##"fill="#ffffff""##));
    // A request names light, dark, or both, each once.
    for (schemes, message) in [
        (json!([]), "`colorSchemes` is empty: light, dark, or both"),
        (
            json!(["light", "light"]),
            "`colorSchemes` names `light` twice",
        ),
        (json!(["sepia"]), "`colorSchemes` `sepia`: light or dark"),
    ] {
        let mut wrong = request(&document, text);
        wrong["colorSchemes"] = schemes;
        let (status, response) = engine(&wrong);
        assert_eq!(status, 1);
        assert_eq!(response["error"], message);
    }
}

#[test]
fn a_transparent_png_keeps_the_colors_of_its_edges() {
    use base64::Engine as _;
    let (_directory, root) = project();
    let document = root.join("report.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\n#| fig-format: png\nIMPORT MODULE summaries.*; FROM heavy_by_origin |> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n```\n";
    let mut both = request(&document, text);
    both["colorSchemes"] = json!(["light", "dark"]);
    let (status, response) = engine(&both);
    assert_eq!(status, 0, "{response}");
    let outputs = response["cells"][0]["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 2);
    let decode = |output: &Value| {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(output["data"]["image/png"].as_str().unwrap())
            .unwrap();
        let image = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(image.get_pixel(0, 0)[3], 0);
        image
    };
    let light = decode(&outputs[0]);
    let image = decode(&outputs[1]);
    assert_ne!(light, image);
    // The faint edges of the dark scheme's light text keep its light color, with straight alpha,
    // as PNG stores it, and not its color times its alpha, which draws dark fringes.
    let faint: Vec<u8> = (image.pixels())
        .filter(|pixel| pixel[3] > 0 && pixel[3] < 64)
        .map(|pixel| pixel[0])
        .collect();
    assert!(!faint.is_empty());
    assert!(
        faint.iter().filter(|&&red| red > 150).count() * 2 > faint.len(),
        "{faint:?}"
    );
}

/// The configuration that the header `header` gives the page's loader.
fn runtime_config(header: &str) -> Value {
    let needle = "id=\"avenger-runtime\">";
    let start = header.find(needle).expect("a configuration") + needle.len();
    let end = start + header[start..].find("</script>").unwrap();
    serde_json::from_str(&header[start..end].replace("<\\/", "</")).unwrap()
}

const IMAGE_CELL: &str = "```{avenger-sql}\nIMPORT MODULE avenger.tools.*;\nFROM UNNEST([STRUCT(1 AS x, 1 AS y)]) |> AGGREGATE mark_image(x => x, y => y, image => 'logos/a.png', tools => [tooltip()]) AS chart\n```\n";

fn page_images(root: &Path, images: &str) -> Value {
    let document = root.join("reports/nested/page.av.qmd");
    std::fs::create_dir_all(document.parent().unwrap()).unwrap();
    std::fs::write(&document, IMAGE_CELL).unwrap();
    std::fs::write(
        root.join("avenger.toml"),
        format!("[data]\nroot = 'tables'\n[images]\nroot = '{images}'"),
    )
    .unwrap();
    let logos = root.join(images).join("logos");
    std::fs::create_dir_all(&logos).unwrap();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([20, 50, 60, 255]))
        .save(logos.join("a.png"))
        .unwrap();
    std::fs::write(logos.join("b.svg"), "<svg/>").unwrap();
    std::fs::write(logos.join("private.csv"), "private").unwrap();
    let mut req = request(&document, IMAGE_CELL);
    req["interactive"] = json!(true);
    req["projectDir"] = json!(root);
    req
}

fn published_images(req: &Value) -> PathBuf {
    let (status, response) = engine(req);
    assert_eq!(status, 0, "{response}");
    assert!(response.get("warnings").is_none(), "{response}");
    assert_eq!(live(&response), [true]);
    let config = runtime_config(response["header"].as_str().unwrap());
    let base = config["imageBaseUrl"].as_str().expect("an image base");
    assert!(base.ends_with('/'));
    let doc = Path::new(req["document"].as_str().unwrap());
    std::fs::canonicalize(doc.parent().unwrap().join(base)).unwrap()
}

#[test]
fn a_page_publishes_images_for_the_first_draw_and_later_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let req = page_images(&root, "assets/photos");
    for _ in 0..2 {
        let base = published_images(&req);
        assert!(base.starts_with(root.join("_avenger/images")));
        let logos = base.join("logos");
        assert_eq!(
            std::fs::read(logos.join("a.png")).unwrap(),
            std::fs::read(root.join("assets/photos/logos/a.png")).unwrap()
        );
        assert_eq!(std::fs::read(logos.join("b.svg")).unwrap(), b"<svg/>");
        assert!(!logos.join("private.csv").exists());
    }
}

#[test]
fn static_and_interactive_pages_reject_the_same_out_of_root_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut req = page_images(&root, "images");
    std::fs::copy(root.join("images/logos/a.png"), root.join("private.png")).unwrap();
    req["text"] = json!(IMAGE_CELL.replace("logos/a.png", "../private.png"));
    req["colorSchemes"] = json!(["light", "dark"]);
    let mut messages = vec![];
    for interactive in [false, true] {
        req["interactive"] = json!(interactive);
        let (status, page) = engine(&req);
        assert_eq!(status, 0, "{page}");
        let warnings = page["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{page}");
        let message = warnings[0].as_str().unwrap();
        assert!(
            message.contains("../private.png") && message.contains("image root"),
            "{message}"
        );
        messages.push(message.to_owned());
        assert_eq!(live(&page), [interactive]);
    }
    assert_eq!(messages[0], messages[1]);
}

#[test]
fn simultaneous_documents_and_distinct_avenger_projects_share_a_site() {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().canonicalize().unwrap();
    let request_for = |name: &str| {
        let mut req = page_images(&site.join(name), "images");
        req["projectDir"] = json!(site);
        req
    };
    let first = request_for("one");
    let mut second = first.clone();
    let other = site.join("one/other.av.qmd");
    std::fs::write(&other, IMAGE_CELL).unwrap();
    second["document"] = json!(other);
    let thread = std::thread::spawn(move || published_images(&second));
    let a = published_images(&first);
    assert_eq!(a, thread.join().unwrap());
    let second = request_for("two");
    std::fs::write(site.join("two/images/logos/b.svg"), "second").unwrap();
    let b = published_images(&second);
    assert_ne!(a, b);
    assert_eq!(std::fs::read(a.join("logos/b.svg")).unwrap(), b"<svg/>");
    assert_eq!(std::fs::read(b.join("logos/b.svg")).unwrap(), b"second");
    // Removing the last image clears only this source's resources.
    std::fs::remove_dir_all(site.join("one/images/logos")).unwrap();
    let mut changed = first;
    changed["text"] = json!(IMAGE_CELL.replace(
        "mark_image(x => x, y => y, image => 'logos/a.png'",
        "mark_symbol(x => x, y => y"
    ));
    let (status, response) = engine(&changed);
    assert_eq!(status, 0, "{response}");
    let config = runtime_config(response["header"].as_str().unwrap());
    assert!(config["imageBaseUrl"]
        .as_str()
        .unwrap()
        .contains("_avenger/images/"));
    assert!(!a.exists());
    assert!(b.join("logos/b.svg").exists());
}

#[test]
fn a_static_request_skips_publication_and_a_failed_publication_keeps_the_still() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut req = page_images(&root, "images");
    req["interactive"] = json!(false);
    let (status, response) = engine(&req);
    assert_eq!(status, 0, "{response}");
    assert!(svg_of(&response, 0, 0).contains("data:image/png"));
    assert!(!root.join("_avenger").exists());
    std::fs::create_dir(root.join("_avenger")).unwrap();
    std::fs::write(root.join("_avenger/images"), "keep").unwrap();
    req["interactive"] = json!(true);
    let (status, response) = engine(&req);
    assert_eq!(status, 0, "{response}");
    assert!(response["header"].is_null());
    assert!(response["warnings"][0]
        .as_str()
        .unwrap()
        .contains("cannot publish images"));
    assert!(svg_of(&response, 0, 0).contains("data:image/png"));
    assert_eq!(
        std::fs::read(root.join("_avenger/images")).unwrap(),
        b"keep"
    );
}

#[test]
fn a_chart_with_tools_draws_interactively_from_the_project_s_runtime() {
    let (_directory, root) = project();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    let document = root.join("reports/report.av.qmd");
    std::fs::write(&document, "").unwrap();
    std::fs::write(root.join("styles/main.css"), "@import 'theme.css';").unwrap();
    std::fs::write(root.join("styles/theme.css"), "mark { opacity: 0.5; }").unwrap();
    let text = "```{avenger-sql}\nIMPORT MODULE avenger.tools.*;\nIMPORT MODULE summaries.*; FROM heavy_by_origin |> AGGREGATE mark_bar(x => Origin, y => cars, tools => [navigate(), tooltip()]) AS chart\n```\n\n```{avenger-sql}\nFROM heavy_by_origin |> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n```\n\n```{avenger-sql}\nFROM UNNEST([STRUCT(1 AS x, 1 AS y)]) |> AGGREGATE mark_image(x => x, y => y, image => 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYPj/HwADAgH/eL9GtQAAAABJRU5ErkJggg==', tools => [tooltip()]) AS chart\n```\n";
    let mut interactive = request(&document, text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    // The chart with tools has its element alone, at the size of the image that a format without
    // scripts shows, with the room of its height, and takes the width of its container.
    let outputs = response["cells"][0]["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 1);
    let html = outputs[0]["data"]["text/html"].as_str().unwrap();
    let (_, image) = engine(&request(&document, text));
    let svg = svg_of(&image, 0, 0);
    let side = |name: &str| {
        let value = svg.split(&format!("{name}=\"")).nth(1).unwrap();
        value
            .split('"')
            .next()
            .unwrap()
            .parse::<f32>()
            .unwrap()
            .round()
    };
    let [width, height] = [side("width"), side("height")];
    assert!(
        html.starts_with(&format!(
            "<avenger-chart width=\"{width}\" height=\"{height}\" \
             style=\"display: block; height: {height}px\" out-width=\"100%\">"
        )),
        "{html}"
    );
    // The element holds its own chart: the document declares no selection, so its page runs no
    // graph, and the chart is of no group.
    assert!(
        html.contains("<script type=\"application/vnd.avenger.chart+base64\">"),
        "{html}"
    );
    assert!(
        !html.contains("graph=") && !html.contains("group="),
        "{html}"
    );
    assert!(response.get("warnings").is_none(), "{response}");
    // The chart without tools has its element too, and so does a chart of image marks, whose
    // images the page fetches.
    assert_eq!(live(&response), [true, true, true], "{response}");
    let config = runtime_config(response["header"].as_str().unwrap());
    assert!(config["worker"].is_null());
    let asset = |value: &Value| {
        let url = value.as_str().unwrap();
        assert!(url.starts_with("../_avenger/published/assets/"), "{url}");
        let path = document.parent().unwrap().join(url);
        assert!(path.is_file(), "{url}");
        path
    };
    for key in ["element", "views", "glue", "wasm"] {
        asset(&config[key]);
    }
    let font = asset(&config["fonts"][0]);
    assert_eq!(&std::fs::read(font).unwrap()[..2], &[0x1f, 0x8b]);
    assert_eq!(config["styles"]["entry"], "styles/main.css");
    assert_eq!(
        config["styles"]["files"]["styles/theme.css"],
        "mark { opacity: 0.5; }"
    );
    assert_eq!(config["colorSchemes"], json!(["light"]));
    // A document with a dark theme gives both schemes.
    let mut both = interactive.clone();
    both["colorSchemes"] = json!(["light", "dark"]);
    let (_, response) = engine(&both);
    let config = runtime_config(response["header"].as_str().unwrap());
    assert_eq!(config["colorSchemes"], json!(["light", "dark"]));
    // A second request leaves the runtime as it is, since a preview renders again on a change.
    let path = asset(&config["element"]);
    let modified = || std::fs::metadata(&path).unwrap().modified().unwrap();
    let before = modified();
    let (status, _) = engine(&interactive);
    assert_eq!(status, 0);
    assert_eq!(modified(), before);
    // A runtime that cannot be written leaves the charts as images, with a warning.
    std::fs::remove_dir_all(root.join("_avenger")).unwrap();
    std::fs::write(root.join("_avenger"), "").unwrap();
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    assert!(response.get("header").is_none(), "{response}");
    assert!(
        response["warnings"][0]
            .as_str()
            .unwrap()
            .contains("the charts stay images"),
        "{response}"
    );
    assert_eq!(elements_of(&response), [None, None, None], "{response}");
    assert!(svg_of(&response, 0, 0).starts_with("<svg"), "{response}");
    std::fs::remove_file(root.join("_avenger")).unwrap();
    // A request of a format that runs no scripts has no element, no header, and no runtime.
    let (status, response) = engine(&request(&document, text));
    assert_eq!(status, 0, "{response}");
    assert_eq!(response["cells"][0]["outputs"].as_array().unwrap().len(), 1);
    assert!(response.get("header").is_none(), "{response}");
    assert!(!root.join("_avenger").exists());
}

#[test]
fn a_request_of_another_protocol_names_the_side_to_update() {
    let directory = tempfile::tempdir().unwrap();
    let document = directory.path().join("alone.av.qmd");
    std::fs::write(&document, "").unwrap();
    let mut newer = request(&document, "");
    newer["protocol"] = json!(3);
    let (status, response) = engine(&newer);
    assert_eq!(status, 1);
    assert_eq!(
        response,
        json!({
            "protocol": 2,
            "error": "this project's extension speaks protocol 3, newer than this avenger's 2: upgrade avenger",
        })
    );
    let mut older = request(&document, "");
    older["protocol"] = json!(0);
    let (_, response) = engine(&older);
    assert!(
        response["error"]
            .as_str()
            .unwrap()
            .ends_with("run `avenger quarto2-init` to update it"),
        "{response}"
    );
    // A missing document fails the request.
    let (status, response) = engine(&request(&directory.path().join("missing.av.qmd"), ""));
    assert_eq!(status, 1);
    assert!(
        response["error"]
            .as_str()
            .unwrap()
            .contains("missing.av.qmd"),
        "{response}"
    );
}

#[test]
fn a_png_has_its_size_in_css_pixels() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("avenger.toml"), "").unwrap();
    let document = directory.path().join("alone.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\n#| fig-format: retina\n#| fig-width: 3\n#| fig-height: 2\n#| error: true\nFROM UNNEST([1, 2]) AS a |> AGGREGATE mark_bar(x => a, y => a) AS chart\n```\n";
    use base64::Engine as _;
    let png = text.replace("retina", "png");
    for (source, expected) in [
        (text.to_string(), (576, 384)),
        (
            png.replace("fig-format: png", "fig-format: png\n#| fig-dpi: 150"),
            (450, 300),
        ),
    ] {
        let mut req = request(&document, &source);
        req["image"]["scale"] = json!(0.0); // Both cell overrides take precedence.
        let (status, response) = engine(&req);
        assert_eq!(status, 0, "{response}");
        let output = &response["cells"][0]["outputs"][0];
        assert_eq!(
            output["metadata"]["image/png"],
            json!({"width":288.0,"height":192.0}),
            "{output}"
        );
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(output["data"]["image/png"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            image::load_from_memory(&bytes)
                .unwrap()
                .to_rgba8()
                .dimensions(),
            expected
        );
    }
    let mut req = request(&document, &png);
    req["image"]["scale"] = json!(0.);
    let (status, response) = engine(&req);
    assert_eq!(status, 0, "{response}");
    let error = &response["cells"][0]["outputs"][0];
    assert_eq!(error["output_type"], "error", "{error}");
    assert!(error["evalue"].as_str().unwrap().contains("PNG scale"));
}

#[test]
fn the_charts_of_a_document_share_one_graph_whose_selections_filter_them() {
    use avenger_query_graph::chart_graph::ChartGraph;
    use avenger_selection::{Clause, Condition};
    use std::{collections::BTreeMap, sync::Arc};
    let (_directory, root) = project();
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4"/></svg>"#;
    std::fs::create_dir_all(root.join("images")).unwrap();
    std::fs::write(root.join("images/first.svg"), svg).unwrap();
    std::fs::write(root.join("images/later.svg"), svg).unwrap();
    let document = root.join("linked-cars.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\nDECLARE brush SELECTION;\nIMPORT MODULE avenger.tools.*;\nIMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE mark_symbol(x => Horsepower, y => Miles_per_Gallon, id => 'scatter', tools => [select(&brush, type => interval(channels => ['x']))]) AS chart\n```\n\n```{avenger-sql}\nFROM vega_datasets.cars |> AGGREGATE mark_symbol(x => Horsepower, y => Acceleration, fill => IF(brush, value('steelblue'), value('lightgray'))) AS chart\n```\n\n```{avenger-sql}\nFROM vega_datasets.cars |> WHERE brush |> AGGREGATE mark_bar(x => Origin, y => COUNT(*)) AS chart\n```\n";
    // Only the filename changes when the brush removes low-horsepower cars.
    let text = format!("{text}\n```{{avenger-sql}}\nFROM vega_datasets.cars |> WHERE brush |> AGGREGATE MIN(Horsepower) AS hp |> AGGREGATE mark_image(x => 1, y => 1, image => IF(hp < 150, 'first.svg', 'later.svg')) AS chart\n```\n");
    let mut interactive = request(&document, &text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    assert!(response.get("warnings").is_none(), "{response}");
    // Each chart has an element for its output of the shared graph.
    let mut graphs = Vec::new();
    for cell in 0..4 {
        let outputs = response["cells"][cell]["outputs"].as_array().unwrap();
        assert_eq!(outputs.len(), 1, "{response}");
        let html = outputs[0]["data"]["text/html"].as_str().unwrap();
        assert!(html.contains(&format!("output=\"{cell}\"")), "{html}");
        graphs.push(
            html.split("graph=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
                .to_string(),
        );
    }
    assert!(graphs.iter().all(|graph| *graph == graphs[0]));
    // The page loads the library that runs graphs.
    let config = runtime_config(response["header"].as_str().unwrap());
    assert!(config["worker"].is_string());
    let images = root.join(config["imageBaseUrl"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(images.join("later.svg")).unwrap(),
        svg
    );
    // The graph runs without the project: a brush of the scatter's horsepower filters the bars,
    // and leaves the scatter's chart as it is.
    let bytes = std::fs::read(root.join("_avenger/published/graphs").join(&graphs[0])).unwrap();
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(&bytes, &session.state()).unwrap();
    let chart = |batches: &[arrow::array::RecordBatch]| {
        use arrow::array::AsArray;
        batches[0].column(0).as_binary_view().value(0).to_vec()
    };
    let empty = block(graph.run(&BTreeMap::new(), None));
    let clause = Clause::new("scatter").condition(Condition::Range {
        column: "Horsepower".into(),
        channel: None,
        ends: Arc::new(arrow::array::Float64Array::from(vec![150.0, 230.0])),
        exclude_start: false,
        exclude_end: false,
        cells: None,
    });
    let brushed = BTreeMap::from([("brush".to_string(), vec![clause])]);
    let brushed = block(graph.run(&brushed, None));
    assert_eq!(chart(&empty[0]), chart(&brushed[0]));
    assert_ne!(chart(&empty[2]), chart(&brushed[2]));
    assert_ne!(chart(&empty[3]), chart(&brushed[3]));
}

/// The charts of a document whose queries read no selection restyle by each other's selections
/// with the smaller library: each element holds its own chart, in the document's group, and the
/// page has no graph.
#[test]
fn the_charts_of_a_document_that_only_restyle_share_a_group_without_a_graph() {
    let (_directory, root) = project();
    let document = root.join("restyled.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\nDECLARE brush SELECTION;\nIMPORT MODULE avenger.tools.*;\nIMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE mark_symbol(x => Horsepower, y => Miles_per_Gallon, id => 'scatter', tools => [select(&brush, type => interval(channels => ['x']))]) AS chart\n```\n\n```{avenger-sql}\nFROM vega_datasets.cars |> AGGREGATE mark_symbol(x => Horsepower, y => Acceleration, fill => IF(brush, value('steelblue'), value('lightgray'))) AS chart\n```\n\n```{avenger-sql}\nFROM vega_datasets.cars |> AGGREGATE mark_bar(x => Origin, y => COUNT(*), tools => [tooltip()]) AS chart\n```\n";
    let mut interactive = request(&document, text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    assert!(response.get("warnings").is_none(), "{response}");
    let element = |cell: usize| {
        let outputs = response["cells"][cell]["outputs"].as_array().unwrap();
        assert_eq!(outputs.len(), 1, "{response}");
        outputs[0]["data"]["text/html"].as_str().unwrap()
    };
    // The brushed scatter and the restyled one are of the document's group, with their charts.
    for cell in 0..2 {
        let html = element(cell);
        assert!(html.contains(" group=\"document\">"), "{html}");
        assert!(
            html.contains("<script type=\"application/vnd.avenger.chart+base64\">"),
            "{html}"
        );
        assert!(!html.contains("graph="), "{html}");
    }
    // The bars read no selection, so they are of no group.
    assert!(!element(2).contains("group="), "{}", element(2));
    assert!(!root.join("_avenger/published/graphs").exists());
    let config = runtime_config(response["header"].as_str().unwrap());
    assert!(config["worker"].is_null());
}

/// Each chart of a document declares every selection that the document declares before it, as
/// the charts of one script do. A chart without a tool whose part names no selection is still
/// of no group: it draws its own chart, which no selection restyles.
#[test]
fn a_chart_that_names_no_selection_is_of_no_group_after_a_selection_s_declare() {
    let (_directory, root) = project();
    let document = root.join("plain.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\nDECLARE brush SELECTION;\nIMPORT MODULE avenger.tools.*;\nIMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE mark_symbol(x => Horsepower, y => Miles_per_Gallon, id => 'scatter', tools => [select(&brush, type => interval(channels => ['x']))]) AS chart\n```\n\n```{avenger-sql}\nFROM vega_datasets.cars |> AGGREGATE mark_bar(x => Origin, y => COUNT(*)) AS chart\n```\n";
    let mut interactive = request(&document, text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    let html = |cell: usize| {
        response["cells"][cell]["outputs"][0]["data"]["text/html"]
            .as_str()
            .unwrap()
    };
    // The scatter is of the document's group, and the bars are of none.
    assert!(html(0).contains(" group=\"document\""), "{response}");
    assert!(
        !html(1).contains("group=") && !html(1).contains("graph="),
        "{response}"
    );
}

/// The rows of a run of a page's graph, run to its end on a runtime of the test's own.
fn block<T>(future: impl std::future::Future<Output = datafusion::common::Result<T>>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(future).unwrap()
}

/// The evaluator of `chart`, as a page's view holds one.
fn evaluator_of(chart: avenger_chart::Chart) -> avenger_chart_eval::ChartEvaluator {
    let engine = avenger_sql_project::charts::label_engine();
    let cascade = avenger_style::chart_cascade("#ffffff", false, [], []);
    let registry = avenger_chart_eval::Registry::new();
    avenger_chart_eval::ChartEvaluator::new(chart, cascade, engine, registry).unwrap()
}

/// A page follows the variables of its widgets. A cell whose chart reads the variable of a
/// widget is of the page's graph, with the cell of the widget before it or after it, and so is
/// a cell whose chart reads the variable through a `SET` and declares no tool and no selection.
/// The cell of the widget is of the graph too, so its changes reach the graph, and its own chart
/// keeps its rows when the widget moves. The render has no warning.
#[test]
fn a_chart_that_reads_the_variable_of_a_widget_follows_it_in_the_page() {
    use avenger_query_graph::chart_graph::ChartGraph;
    use avenger_selection::{Clause, Condition};
    use std::{collections::BTreeMap, sync::Arc};
    let (_directory, root) = project();
    let document = root.join("widgets.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\nDECLARE brush SELECTION;\nDECLARE bins_text STRING DEFAULT '20' WITH STREAM;\nDECLARE bins INT64;\nDECLARE twice INT64;\nIMPORT MODULE avenger.tools.*;\nIMPORT MODULE avenger.controls.text_input;\nIMPORT MODULE avenger.controls.slider;\nIMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE mark_symbol(x => Horsepower, y => Miles_per_Gallon, id => 'scatter', tools => [select(&brush, type => interval(channels => ['x']))]) AS chart\n```\n\n```{avenger-sql}\nFROM one_row |> SELECT text_input(bins_text, &bins_text) AS controls\n```\n\n```{avenger-sql}\nSET bins = CAST(bins_text AS INT64);\nSET twice = bins * 2;\nFROM vega_datasets.cars |> WHERE brush |> AGGREGATE mark_bar(x => bin(Horsepower, maxbins => bins), y => COUNT(*)) AS chart\n```\n\n```{avenger-sql}\nFROM vega_datasets.cars |> ORDER BY Name |> LIMIT twice |> AGGREGATE mark_bar(x => Origin, y => COUNT(*)) AS chart\n```\n\n```{avenger-sql}\nDECLARE least INT64 DEFAULT 100 WITH STREAM;\nFROM vega_datasets.cars |> WHERE brush |> AGGREGATE slider(least, &least, Horsepower) AS controls\n```\n";
    let mut interactive = request(&document, text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    assert!(response.get("warnings").is_none(), "{response}");
    // Each cell has its element of the one graph, at its output: the brushed scatter, the bars
    // that read `bins` before the cell of its widget, the widget, the bars that read `bins`
    // through the `SET` of `twice`, which declare no tool and read no selection, and the widget
    // of `least`, which the brush filters.
    let mut graphs = Vec::new();
    for cell in 0..5 {
        let outputs = response["cells"][cell]["outputs"].as_array().unwrap();
        assert_eq!(outputs.len(), 1, "{response}");
        let html = outputs[0]["data"]["text/html"].as_str().unwrap();
        assert!(html.contains(&format!("output=\"{cell}\"")), "{html}");
        let graph = html.split("graph=\"").nth(1).unwrap();
        graphs.push(graph.split('"').next().unwrap().to_string());
    }
    assert!(graphs.iter().all(|graph| *graph == graphs[0]));
    let config = runtime_config(response["header"].as_str().unwrap());
    assert!(config["worker"].is_string());

    // The graph runs without the project. A new value of `bins` gives the bars of both cells
    // that read it other rows, and leaves the scatter and the two widgets as they are.
    let bytes = std::fs::read(root.join("_avenger/published/graphs").join(&graphs[0])).unwrap();
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(&bytes, &session.state()).unwrap();
    let chart = |batches: &[arrow::array::RecordBatch]| {
        use arrow::array::AsArray;
        batches[0].column(0).as_binary_view().value(0).to_vec()
    };
    let first = block(graph.run(&BTreeMap::new(), None));
    let edit = avenger_chart::events::frame(&[avenger_chart::events::Event {
        ty: avenger_chart::events::types::INPUT.into(),
        mark_id: Some("text_input_1.editor".into()),
        key_texts: vec![Some("10".into())],
        ..Default::default()
    }]);
    assert!(block(graph.update(
        vec![edit],
        None,
        false,
        &Default::default(),
    )));
    let moved = block(graph.run(&BTreeMap::new(), None));
    for (cell, follows) in [false, true, true, true, false].into_iter().enumerate() {
        let same = chart(&first[cell]) == chart(&moved[cell]);
        assert_eq!(same, !follows, "cell {}", cell + 1);
    }
    // A brush filters the bars and the rows that the widget of `least` fits its domain to.
    let clause = Clause::new("scatter").condition(Condition::Range {
        column: "Horsepower".into(),
        channel: None,
        ends: Arc::new(arrow::array::Float64Array::from(vec![150.0, 230.0])),
        exclude_start: false,
        exclude_end: false,
        cells: None,
    });
    let brushed_clauses = BTreeMap::from([("brush".to_string(), vec![clause])]);
    assert!(block(graph.update(
        Vec::new(),
        None,
        true,
        &brushed_clauses,
    )));
    let brushed = block(graph.run(&brushed_clauses, None));
    for (cell, follows) in [false, false, true, false, true].into_iter().enumerate() {
        let same = chart(&moved[cell]) == chart(&brushed[cell]);
        assert_eq!(same, !follows, "cell {}", cell + 1);
    }

    // A static request draws images, which follow nothing, and has no warning.
    let (status, response) = engine(&request(&document, text));
    assert_eq!(status, 0, "{response}");
    assert!(response.get("warnings").is_none(), "{response}");
}

/// The widgets of two cells that take generated ids are two widgets: each takes the id that the
/// document's script gives it, as `check` and an editor show it, so the clauses that the two
/// write to one selection have two owners, and the selection holds both. A cell runs as a part
/// of the document's script, from the analysis of the whole document, which counts the ids.
#[test]
fn the_widgets_of_two_cells_take_the_ids_of_the_document() {
    use avenger_query_graph::chart_graph::ChartGraph;
    use std::collections::BTreeMap;
    let (_directory, root) = project();
    let document = root.join("ids.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\nDECLARE f SELECTION; DECLARE origin_q STRING DEFAULT '' WITH STREAM; DECLARE name_q STRING DEFAULT '' WITH STREAM;\nIMPORT MODULE avenger.controls.text_input;\nIMPORT MODULE vega_datasets; SET f = IF(origin_q != '', Origin = origin_q, NULL) OPTIONS (id='origin_filter'); SET f = IF(name_q != '', Name = name_q, NULL) OPTIONS (id='name_filter'); FROM one_row |> SELECT text_input(origin_q, &origin_q) AS controls\n```\n\n```{avenger-sql}\nFROM one_row |> SELECT text_input(name_q, &name_q) AS controls\n```\n\n```{avenger-sql}\nFROM vega_datasets.cars |> WHERE f |> AGGREGATE mark_bar(x => Origin, y => COUNT(*)) AS chart\n```\n";
    let mut interactive = request(&document, text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    let html = response["cells"][0]["outputs"][0]["data"]["text/html"]
        .as_str()
        .unwrap();
    let graph = html.split("graph=\"").nth(1).unwrap();
    let graph = graph.split('"').next().unwrap();
    let bytes = std::fs::read(root.join("_avenger/published/graphs").join(graph)).unwrap();
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(&bytes, &session.state()).unwrap();
    let ran = block(graph.run(&BTreeMap::new(), None));
    let field_id = |cell: usize| {
        use arrow::array::AsArray;
        let bytes = ran[cell][0].column(0).as_binary_view().value(0).to_vec();
        let chart = avenger_chart::Chart::from_bytes(bytes).unwrap();
        let mut evaluator = evaluator_of(chart);
        let host = avenger_style::HostInputs::sized(640.0, 400.0);
        let evaluated = evaluator.evaluate(&host).unwrap();
        let fields: Vec<_> = evaluated
            .boxes
            .iter()
            .filter_map(|b| b.text_input.as_ref().map(|f| f.owner.id.clone()))
            .collect();
        let [id] = fields.as_slice() else {
            panic!("one text_input: {fields:#?}");
        };
        id.clone()
    };
    assert_eq!(
        [field_id(0), field_id(1)],
        ["text_input_1.editor", "text_input_2.editor"]
    );
}

/// A slider beside the chart that reads its variable, in one cell: the slider has a `domain` and
/// no column, so its aggregate reads the table only for its rows, while the chart reads a column
/// of it. The cell's chart is of the document's graph, without a warning, and the graph builds
/// another chart for another value of the slider.
#[test]
fn a_slider_beside_its_chart_in_one_cell_follows_in_the_page() {
    use avenger_query_graph::chart_graph::ChartGraph;
    use std::collections::BTreeMap;
    let (_directory, root) = project();
    let document = root.join("beside.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\nDECLARE bins_text STRING DEFAULT '10' WITH STREAM;\nDECLARE bins INT64;\nIMPORT MODULE avenger.controls.text_input;\nSET bins = CAST(bins_text AS INT64);\nIMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE hconcat(text_input(bins_text, &bins_text), mark_bar(x => bin(Miles_per_Gallon, maxbins => bins), y => COUNT(*))) AS chart\n```\n";
    let mut interactive = request(&document, text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    assert!(response.get("warnings").is_none(), "{response}");
    let html = response["cells"][0]["outputs"][0]["data"]["text/html"]
        .as_str()
        .unwrap();
    let graph = html
        .split("graph=\"")
        .nth(1)
        .expect("an element of a graph");
    let graph = graph.split('"').next().unwrap();
    let bytes = std::fs::read(root.join("_avenger/published/graphs").join(graph)).unwrap();
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(&bytes, &session.state()).unwrap();
    let chart = |batches: &[arrow::array::RecordBatch]| {
        use arrow::array::AsArray;
        batches[0].column(0).as_binary_view().value(0).to_vec()
    };
    let first = block(graph.run(&BTreeMap::new(), None));
    let edit = avenger_chart::events::frame(&[avenger_chart::events::Event {
        ty: avenger_chart::events::types::INPUT.into(),
        mark_id: Some("text_input_1.editor".into()),
        key_texts: vec![Some("30".into())],
        ..Default::default()
    }]);
    assert!(block(graph.update(
        vec![edit],
        None,
        false,
        &Default::default(),
    )));
    let moved = block(graph.run(&BTreeMap::new(), None));
    assert_ne!(chart(&first[0]), chart(&moved[0]));
}

/// The size of an element: a chart has the width and the height of its image as its natural
/// size, and takes the width of its container, with an `out-width` of the whole width. The page
/// gives a chart of widgets alone the height that its widgets need at the width that it gets. A
/// `fig-width` of a cell is the width of its chart, which the chart keeps.
#[test]
fn a_chart_of_widgets_alone_fills_its_container() {
    let (_directory, root) = project();
    let document = root.join("sizes.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = "```{avenger-sql}\nDECLARE bins INT64 DEFAULT 10 WITH STREAM;\nDECLARE most INT64 DEFAULT 100 WITH STREAM;\nIMPORT MODULE avenger.controls.slider;\nIMPORT MODULE vega_datasets; FROM one_row |> SELECT vconcat(slider(bins, &bins, domain => [5, 50], step => 5), slider(most, &most, domain => [50, 200], step => 10)) AS controls\n```\n\n```{avenger-sql}\n#| fig-width: 3\nDECLARE narrow_bins INT64 DEFAULT 10 WITH STREAM;\nFROM one_row |> SELECT slider(narrow_bins, &narrow_bins, domain => [5, 50], step => 5) AS controls\n```\n\n```{avenger-sql}\nFROM vega_datasets.cars |> AGGREGATE mark_bar(x => bin(Horsepower, maxbins => bins), y => COUNT(*)) AS chart\n```\n";
    let mut interactive = request(&document, text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    assert!(response.get("warnings").is_none(), "{response}");
    let sized = |cell: usize| {
        let outputs = response["cells"][cell]["outputs"].as_array().unwrap();
        let html = outputs[0]["data"]["text/html"].as_str().unwrap();
        let attributes = html.strip_prefix("<avenger-chart ").unwrap();
        attributes.split(" graph=").next().unwrap().to_string()
    };
    let number = |sized: &str, name: &str| -> f64 {
        let value = sized.split(&format!("{name}=\"")).nth(1).unwrap();
        value.split('"').next().unwrap().parse().unwrap()
    };
    let panel = sized(0);
    assert!(panel.ends_with(" out-width=\"100%\""), "{panel}");
    assert!(number(&panel, "width") > 0.0 && number(&panel, "height") > 0.0);
    // Three inches, at the 96 pixels of an inch of CSS.
    let narrow = sized(1);
    assert!(narrow.ends_with(" fixed=\"width\""), "{narrow}");
    assert!(!narrow.contains("out-width"), "{narrow}");
    assert_eq!(number(&narrow, "width"), 288.0);
    let chart = sized(2);
    assert!(chart.ends_with(" out-width=\"100%\""), "{chart}");
    assert!(number(&chart, "width") > 0.0 && number(&chart, "height") > 0.0);
}

/// A plain chart, without a tool, a widget, or a selection.
const BARS: &str = "IMPORT MODULE summaries.*; FROM heavy_by_origin |> AGGREGATE mark_bar(x => Origin, y => cars) AS chart";

/// The response to an interactive request of a document with `front` in its front matter and a
/// cell of [`BARS`] for each of `cells`, the `#|` lines of its options, with `more` added to the
/// request, and the project's root.
fn filled(front: &str, cells: &[&str], more: Value) -> (Value, tempfile::TempDir, PathBuf) {
    let (directory, root) = project();
    let document = root.join("filled.av.qmd");
    std::fs::write(&document, "").unwrap();
    let mut text = format!("---\ntitle: Filled\n{front}---\n");
    for (index, options) in cells.iter().enumerate() {
        let bars = if index == 0 {
            BARS
        } else {
            BARS.trim_start_matches("IMPORT MODULE summaries.*; ")
        };
        text.push_str(&format!("\n```{{avenger-sql}}\n{options}{bars}\n```\n"));
    }
    let mut interactive = request(&document, &text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    for (name, value) in more.as_object().unwrap() {
        interactive[name] = value.clone();
    }
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    assert!(response.get("warnings").is_none(), "{response}");
    (response, directory, root)
}

/// The size attributes of the element of each cell of `response`, after its width, its height,
/// and its style, or none for a cell whose chart is an image. A cell has its element alone, or
/// its images alone.
fn elements_of(response: &Value) -> Vec<Option<String>> {
    (response["cells"].as_array().unwrap().iter())
        .map(|cell| {
            let outputs = cell["outputs"].as_array().unwrap();
            let html = outputs.first()?["data"]["text/html"].as_str()?;
            assert_eq!(outputs.len(), 1, "{cell}");
            let attributes = html.strip_prefix("<avenger-chart ")?;
            let end = attributes.find(['>', '\n']).unwrap();
            let attributes = attributes[..end].split(" graph=").next().unwrap();
            // The style gives the element the room of its height.
            let (size, rest) = attributes.split_once(" style=\"display: block; height: ")?;
            let (room, rest) = rest.split_once("px\"")?;
            assert!(size.ends_with(&format!("height=\"{room}\"")), "{html}");
            Some(rest.trim_start().to_string())
        })
        .collect()
}

/// Whether each cell of `response` has an element, and so no image.
fn live(response: &Value) -> Vec<bool> {
    (elements_of(response).iter())
        .map(Option::is_some)
        .collect()
}

/// A chart takes the width of its container in the page, or the `out-width` of its cell, and draws
/// in a canvas though it declares no tool. A `fig-width` fixes its width, so it then takes no
/// share of its container, and a `fig-height` fixes its height.
#[test]
fn a_chart_takes_the_width_of_its_container_or_its_out_width() {
    let cells = [
        "",
        "#| out-width: 100%\n",
        "#| out-width: 400px\n",
        "#| out-width: 60%\n#| fig-width: 3\n",
        "#| out-width: 60%\n#| fig-height: 2\n",
    ];
    let (response, _directory, root) = filled("", &cells, json!({}));
    let some = |attributes: &str| Some(attributes.to_string());
    assert_eq!(
        elements_of(&response),
        [
            some("out-width=\"100%\""),
            some("out-width=\"100%\""),
            some("out-width=\"400\""),
            some("fixed=\"width\""),
            some("out-width=\"60%\" fixed=\"height\""),
        ]
    );
    // The page loads the library that only draws charts.
    let config = runtime_config(response["header"].as_str().unwrap());
    assert!(config["worker"].is_null());
    assert!(root.join("_avenger").exists());
}

/// The block `avenger` of a document's front matter sets the `out-width` of each cell without
/// its own, and the document's `fig-width` and `fig-height` size the charts of the cells without
/// their own.
#[test]
fn a_document_sets_the_out_width_and_the_sizes_of_its_cells() {
    let front = "avenger:\n  out-width: 80%\n";
    let cells = ["", "#| out-width: 50%\n", "#| fig-width: 3\n"];
    let (response, ..) = filled(front, &cells, json!({}));
    let some = |attributes: &str| Some(attributes.to_string());
    assert_eq!(
        elements_of(&response),
        [
            some("out-width=\"80%\""),
            some("out-width=\"50%\""),
            some("fixed=\"width\"")
        ]
    );

    let front = "fig-width: 4\nfig-height: 2\n";
    let (response, ..) = filled(front, &["", "#| fig-width: 3\n"], json!({}));
    let size = |cell: usize| {
        let html = response["cells"][cell]["outputs"][0]["data"]["text/html"]
            .as_str()
            .unwrap();
        let side = |name: &str| {
            let value = html.split(&format!(" {name}=\"")).nth(1).unwrap();
            value.split('"').next().unwrap().to_string()
        };
        [side("width"), side("height")]
    };
    assert_eq!(size(0), ["384", "192"]);
    assert_eq!(size(1), ["288", "192"]);
    // Each chart keeps both of its dimensions in the page.
    let fixed = some("fixed=\"width height\"");
    assert_eq!(elements_of(&response), [fixed.clone(), fixed]);
}

/// `static: true` in the block `avenger` keeps every chart of the document an image, whatever it
/// declares, and the page loads no runtime.
#[test]
fn a_static_document_keeps_its_charts_images_and_loads_no_runtime() {
    let front = "avenger:\n  static: true\n  out-width: 100%\n";
    let (directory, root) = project();
    let document = root.join("static.av.qmd");
    std::fs::write(&document, "").unwrap();
    let text = format!(
        "---\n{front}---\n\n```{{avenger-sql}}\nIMPORT MODULE avenger.tools.*;\nIMPORT MODULE summaries.*; FROM heavy_by_origin |> AGGREGATE mark_bar(x => Origin, y => cars, tools => [navigate()]) AS chart\n```\n\n```{{avenger-sql}}\n{}\n```\n",BARS.trim_start_matches("IMPORT MODULE summaries.*; ")
    );
    let mut interactive = request(&document, &text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    assert_eq!(elements_of(&response), [None, None]);
    assert!(response.get("header").is_none(), "{response}");
    assert!(!root.join("_avenger").exists());
    drop(directory);
}

/// A document of each kind of widget, as a reader writes one: the widgets in one cell, a
/// histogram that reads every variable, and a scatter whose title reads a `SET` of one.
fn widgets_document(defaults: [&str; 6]) -> String {
    let [bins, power, origins, cyl, by_origin, search] = defaults;
    format!(
        "```{{avenger-sql}}\n\
         DECLARE bins INT64 DEFAULT {bins} WITH STREAM;\n\
         DECLARE power STRUCT<low INT64, high INT64> DEFAULT {power} WITH STREAM;\n\
         DECLARE origins ARRAY<STRING> DEFAULT {origins} WITH STREAM;\n\
         DECLARE cyl INT64 DEFAULT {cyl} WITH STREAM;\n\
         DECLARE by_origin BOOL DEFAULT {by_origin} WITH STREAM;\n\
         DECLARE search STRING DEFAULT {search} WITH STREAM;\n\
         DECLARE widest INT64;\n\
         IMPORT MODULE avenger.controls.*;\n\
         SET widest = power.high - power.low;\n\
         IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE vconcat(\n\
           slider(bins, &bins, domain => [5, 50], step => 5, id => 'bins'),\n\
           range_slider(power, &power, Horsepower, id => 'power'),\n\
           checkboxes(origins, &origins, Origin, id => 'origins'),\n\
           radio(cyl, &cyl, Cylinders, clear_label => 'All', id => 'cyl'),\n\
           radio(by_origin, &by_origin, domain => [FALSE, TRUE], id => 'by_origin'),\n\
           text_input(search, &search, id => 'search')) AS controls\n\
         ```\n\n\
         ```{{avenger-sql}}\n\
         FROM vega_datasets.cars\n\
         |> WHERE Horsepower BETWEEN power.low AND power.high AND Origin IN UNNEST(origins)\n\
              AND (cyl IS NULL OR Cylinders = cyl) AND (search = '' OR Origin = search)\n\
         |> EXTEND IF(by_origin, Origin, 'All cars') AS color\n\
         |> AGGREGATE mark_bar(x => bin(Miles_per_Gallon, maxbins => bins), \
         y => stack(COUNT(*)), fill => color ORDER BY MIN(Name)) AS chart\n\
         ```\n\n\
         ```{{avenger-sql}}\n\
         FROM vega_datasets.cars |> WHERE Horsepower BETWEEN power.low AND power.high\n\
         |> AGGREGATE mark_symbol(x => Horsepower, y => Miles_per_Gallon, \
         title => CONCAT('A range of ', CAST(widest AS STRING)) ORDER BY Name) AS chart\n\
         ```\n"
    )
}

/// A document whose cells read the events of its charts has a graph in the page that follows
/// them: a cell whose chart reads the latest click through a value, and a cell whose chart
/// counts the clicks. The graph of the page's file holds no event. After the frame of a click
/// on a bar, as a view of the page gives it, the graph builds another chart of each cell, and
/// no plan of it reads every event again.
#[test]
fn a_document_that_reads_the_events_follows_them_in_the_page() {
    use avenger_chart::events::{frame, types, Event};
    use std::collections::BTreeMap;
    let (_directory, root) = project();
    let text = "```{avenger-sql}\n\
        DECLARE picked STRING;\n\
        SET picked = IFNULL((FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'click' AND event.mark_id = 'bars' \
                      |> ORDER BY seq DESC |> LIMIT 1 |> SELECT keys.bars.Origin),avenger.previous.picked);\n\
        IMPORT MODULE vega_datasets; CREATE TABLE all_cars AS (FROM vega_datasets.cars |> SELECT Origin);\n\
        CREATE TABLE chosen AS (FROM all_cars |> WHERE picked IS NULL OR Origin = picked);\n\
        FROM chosen \
        |> AGGREGATE mark_bar(x => Origin, y => COUNT(*), id => 'bars', keys => ['Origin']) AS chart\n\
        ```\n\n\
        ```{avenger-sql}\n\
        CREATE TABLE hits (mark_id STRING) AS (FROM avenger.previous.hits
        |> UNION ALL (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'click' |> SELECT event.mark_id));
        FROM hits \
        |> AGGREGATE COUNT(*) AS clicks GROUP BY IFNULL(mark_id, 'none') AS target \
        |> AGGREGATE mark_bar(x => target, y => clicks) AS chart\n\
        ```\n";
    let graph = graph_of(&root, text);
    assert!(graph.reads_events());

    let charts = || {
        let ran = block(graph.run(&BTreeMap::new(), None));
        let chart = |batches: &Vec<arrow::array::RecordBatch>| {
            use arrow::array::AsArray;
            batches[0].column(0).as_binary_view().value(0).to_vec()
        };
        ran.iter().map(chart).collect::<Vec<_>>()
    };
    let first = charts();
    let event = |ty: &str| Event {
        ty: ty.to_string(),
        px: Some(100.0),
        py: Some(200.0),
        mark_id: Some("bars".to_string()),
        instance: Some(1),
        key_texts: vec![Some("Japan".to_string())],
        plot_marks: vec![Some("bars".to_string())],
        inverted_texts: vec![None, None],
        ..Event::default()
    };
    let click = frame(&[
        event(types::MOUSE_DOWN),
        event(types::MOUSE_UP),
        event(types::CLICK),
    ]);
    assert!(block(graph.update(
        vec![click],
        None,
        false,
        &Default::default()
    )));
    let clicked = charts();
    assert_ne!(clicked[0], first[0]);
    assert_ne!(clicked[1], first[1]);
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// The published graph bytes of the document `text`, as the engine writes its file for a page.
fn graph_bytes_of(root: &Path, text: &str) -> Vec<u8> {
    let document = root.join("every.av.qmd");
    std::fs::write(&document, "").unwrap();
    let mut interactive = request(&document, text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    assert!(response.get("warnings").is_none(), "{response}");
    let html = response["cells"][0]["outputs"][0]["data"]["text/html"]
        .as_str()
        .unwrap();
    let graph = html
        .split("graph=\"")
        .nth(1)
        .expect("an element of a graph");
    let graph = graph.split('"').next().unwrap();
    std::fs::read(root.join("_avenger/published/graphs").join(graph)).unwrap()
}

/// The graph of the document `text`, as the engine writes its file for a page.
fn graph_of(root: &Path, text: &str) -> avenger_query_graph::chart_graph::ChartGraph {
    let bytes = graph_bytes_of(root, text);
    let session = avenger_sql::bake::baked_session().unwrap();
    avenger_query_graph::chart_graph::ChartGraph::decode(&bytes, &session.state()).unwrap()
}

/// The text of the chart of `bytes` without what its tables say of nulls: the lines that tell
/// whether a column can hold a null, and the bytes of the streams of the tables, which hold the
/// same schemas. A graph plans a mark before a run binds the variables, so a column that is a
/// constant for one value of a variable can hold a null in the graph's plan.
fn rows_of(bytes: &[u8]) -> String {
    let chart = avenger_chart::Chart::from_bytes(bytes.to_vec()).unwrap();
    (format!("{chart:#?}").lines())
        .map(str::trim_start)
        .filter(|line| !line.starts_with("nullable:") && !line.starts_with("b\""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A page follows each kind of widget with the value that the widget reports. The values are
/// those of the chart's evaluator, as a page's view reports them for a gesture: a number, a
/// struct of two numbers, or a choice made through the event stream. For each, the
/// file of the document's graph builds the charts of a render of the document whose `DEFAULT`
/// is that value.
#[test]
fn a_page_follows_each_kind_of_widget_with_the_value_that_it_reports() {
    use arrow::array::AsArray;
    use std::collections::BTreeMap;
    let (_directory, root) = project();
    let first = [
        "10",
        "(50, 230)",
        "['Europe', 'Japan', 'USA']",
        "NULL",
        "TRUE",
        "''",
    ];
    let first_bytes = graph_bytes_of(&root, &widgets_document(first));
    let baked = avenger_sql::bake::baked_session().unwrap();
    let chart = |batches: &[arrow::array::RecordBatch]| {
        batches[0].column(0).as_binary_view().value(0).to_vec()
    };

    // SQL controls receive input through the event stream.
    use avenger_chart::events::{frame, types, Event};
    for (id, place, default) in [
        ("bins", 0, "5"),
        ("power", 1, "(60, 230)"),
        ("cyl", 3, "3"),
        ("by_origin", 4, "FALSE"),
        ("origins", 2, "['Japan', 'USA']"),
        ("search", 5, "'Japan'"),
    ] {
        let graph =
            avenger_query_graph::chart_graph::ChartGraph::decode(&first_bytes, &baked.state())
                .unwrap();
        let started = block(graph.run(&BTreeMap::new(), None));
        let key = |ty: &str, key: &str| Event {
            ty: ty.into(),
            key: Some(key.into()),
            focused: Some(id.into()),
            ..Default::default()
        };
        let keys = match id {
            "bins" => vec![key(types::KEY_PRESS, "ArrowLeft")],
            "origins" => vec![
                key(types::KEY_PRESS, "Space"),
                key(types::KEY_RELEASE, "Space"),
            ],
            "power" => vec![key(types::KEY_PRESS, "PageUp")],
            "search" => vec![Event {
                ty: types::INPUT.into(),
                mark_id: Some("search.editor".into()),
                key_texts: vec![Some("Japan".into())],
                ..Default::default()
            }],
            _ => vec![key(types::KEY_PRESS, "ArrowRight")],
        };
        assert!(block(graph.update(
            vec![frame(&keys)],
            None,
            false,
            &Default::default()
        )));
        let ran = block(graph.run(&BTreeMap::new(), None));
        let mut defaults = first;
        defaults[place] = default;
        let expected = graph_of(&root, &widgets_document(defaults));
        let expected = block(expected.run(&BTreeMap::new(), None));
        assert_eq!(
            rows_of(&chart(&ran[1])),
            rows_of(&chart(&expected[1])),
            "{id}"
        );
        assert_ne!(chart(&ran[1]), chart(&started[1]), "{id}");
    }
}

/// The outcome of each cell of the document `text` in a project: the message of its error, or
/// `None` for a cell that drew its value. The errors are the outputs of their cells.
fn outcomes(root: &Path, text: &str) -> Vec<Option<String>> {
    let document = root.join("parts.av.qmd");
    std::fs::write(&document, "").unwrap();
    let mut request = request(&document, text);
    request["error"] = json!(true);
    let (status, response) = engine(&request);
    assert_eq!(status, 0, "{response}");
    (response["cells"].as_array().unwrap().iter())
        .map(|cell| {
            let output = &cell["outputs"][0];
            assert!(output.is_object(), "{response}");
            (output["output_type"] == "error")
                .then(|| output["evalue"].as_str().unwrap().to_string())
        })
        .collect()
}

/// The cells of `cells` as a document.
fn cells_document(cells: &[&str]) -> String {
    (cells.iter())
        .map(|cell| format!("```{{avenger-sql}}\n{cell}\n```\n\n"))
        .collect()
}

/// A cell runs as a part of its document's script, from one analysis of the whole document,
/// and fails only for the errors that belong to its part.
#[test]
fn a_cell_fails_only_for_the_errors_of_its_part() {
    let (_directory, root) = project();
    let count = "IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE COUNT(*) AS n";
    // A cell beside a cell with a syntax error inside a statement draws its value.
    let ran = outcomes(
        &root,
        &cells_document(&["FROM vega_datasets.cars |> WHERE", count]),
    );
    assert!(ran[0].is_some() && ran[1].is_none(), "{ran:?}");
    // Text that is no statement could define or set any name, so it fails its cell and each
    // cell after it, and not the cell before it.
    let ran = outcomes(&root, &cells_document(&[count, "SE n = 3", count]));
    assert!(ran[0].is_none(), "{ran:?}");
    assert!(ran[1].is_some(), "{ran:?}");
    let after = ran[2].as_deref().unwrap();
    assert!(after.contains("the cell reads cell 2"), "{after}");
    // A cell whose value is right fails for an error of another statement of the cell.
    let broken = format!("CREATE TABLE broken AS (FROM nope);\n{count}");
    let ran = outcomes(&root, &cells_document(&[count, &broken]));
    assert!(ran[0].is_none(), "{ran:?}");
    assert!(ran[1].as_deref().unwrap().contains("nope"), "{ran:?}");
}

/// The checks over a whole script reach each cell. A `SET` in one cell of a variable that the
/// widget of another cell sets is an error at the `SET`: the cell of the `SET` fails, a later
/// cell that reads the variable fails, and the cell of the widget draws its value.
#[test]
fn a_set_of_the_variable_of_a_widget_of_another_cell_fails_the_cells_that_read_it() {
    let (_directory, root) = project();
    let cells = [
        "DECLARE least STRING DEFAULT '100' WITH STREAM;\nIMPORT MODULE avenger.controls.text_input;\nIMPORT MODULE vega_datasets; FROM one_row |> SELECT text_input(least, &least) AS chart",
        "SET least = '150';\nFROM vega_datasets.cars |> AGGREGATE COUNT(*) AS n",
        "FROM vega_datasets.cars |> WHERE Horsepower >= CAST(least AS INT64) |> AGGREGATE COUNT(*) AS n",
        "FROM vega_datasets.cars |> AGGREGATE COUNT(*) AS n",
    ];
    let ran = outcomes(&root, &cells_document(&cells));
    assert!(ran[0].is_none(), "{ran:?}");
    assert!(
        ran[1]
            .as_deref()
            .unwrap()
            .contains("cannot be assigned by SET"),
        "{ran:?}"
    );
    assert!(
        ran[2]
            .as_deref()
            .unwrap()
            .contains("cannot be assigned by SET"),
        "{ran:?}"
    );
    assert!(ran[3].is_none(), "{ran:?}");
}

/// A cell builds the tables of files that its part reads and no other, so the first cell of a
/// document draws its value when a later cell's table of files does not build.
#[test]
fn a_cell_draws_beside_a_table_of_files_that_does_not_build() {
    let (_directory, root) = project();
    std::fs::write(root.join("data/pairs.csv"), "k,v\na,1\nb,2\n").unwrap();
    // The file has two columns, and the column list one, so its rows fail to load.
    let load = "LOAD DATA OVERWRITE bad (k STRING) FROM FILES \
                (format = 'CSV', uris = ['pairs.csv'], skip_leading_rows = 1)";
    let cells = [
        "IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE COUNT(*) AS n",
        load,
        "FROM bad |> AGGREGATE COUNT(*) AS n",
    ];
    let document = cells_document(&cells);
    let (document_path, mut all) = (root.join("parts.av.qmd"), Vec::new());
    std::fs::write(&document_path, "").unwrap();
    let mut request = request(&document_path, &document);
    request["error"] = json!(true);
    let (status, response) = engine(&request);
    assert_eq!(status, 0, "{response}");
    for cell in response["cells"].as_array().unwrap() {
        all.push(
            cell["outputs"][0]["output_type"]
                .as_str()
                .map(str::to_string),
        );
    }
    // The cell of the statement of files has no value, and the cell that reads its table fails.
    assert_eq!(all[0].as_deref(), Some("display_data"), "{response}");
    assert_eq!(all[1], None, "{response}");
    assert_eq!(all[2].as_deref(), Some("error"), "{response}");
}

#[test]
fn a_cell_draws_the_image_file_at_a_path_from_the_image_root() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("images")).unwrap();
    std::fs::write(root.join("avenger.toml"), "[project]\nname = \"shop\"\n").unwrap();
    let logo = image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]));
    logo.save(root.join("images/red.png")).unwrap();
    let document = root.join("report.av.qmd");
    std::fs::write(&document, "").unwrap();
    let cell = |image: &str| {
        format!("```{{avenger-sql}}\nFROM UNNEST([STRUCT(1 AS x, 1 AS y)]) |> AGGREGATE mark_image(x => x, y => y, image => '{image}') AS chart\n```\n")
    };
    let text = format!(
        "{}\n{}\n{}",
        cell("red.png"),
        cell("none.png"),
        cell("none.png")
    );
    let (status, response) = engine(&request(&document, &text));
    assert_eq!(status, 0, "{response}");
    let picture = r#"href="data:image/png;base64,"#;
    assert!(svg_of(&response, 0, 0).contains(picture));
    // A file that does not exist is a warning of the response, and its mark draws without a
    // picture.
    assert!(!svg_of(&response, 1, 0).contains(picture));
    assert_eq!(
        response["warnings"],
        json!(["the image 'none.png' does not draw: no file 'images/none.png' in the project"])
    );
}

#[test]
fn scheduled_lambdas_in_a_page_read_each_new_step() {
    check_scheduled_labels(
        r#"```{avenger-sql}
-- The first frame advances step to zero.
DECLARE step INT64 DEFAULT -1;
DECLARE commands DEFAULT [STRUCT('a' AS k,1 AS seq),STRUCT('b',3)];
DECLARE players DEFAULT [STRUCT(1 AS x),STRUCT(2 AS x)];
SET step = avenger.previous.step + 1 OPTIONS(every = 'frame');
FROM one_row
|> EXTEND IF(step = 0, 0, step + 1) AS threshold,
    IF(step = 0, 1, 0) AS selected_index, IF(step = 0, 5, -1) AS dx
|> EXTEND ARRAY_TRANSFORM(players, (p,i) ->
      IF(i = selected_index, REPLACE_FIELDS(p, p.x + dx AS x), p)) AS moved,
    ARRAY_TRANSFORM(players, p -> REPLACE_FIELDS(p, p.x + step AS x)) AS cells,
    ARRAY_FILTER(commands, c -> c.seq > threshold) AS pending,
    ARRAY_FIND(commands, c -> c.seq > threshold) AS next_command,
    ARRAY_OFFSET(commands, c -> c.seq > threshold) AS pos,
    ARRAY_INCLUDES(commands, c -> c.seq > threshold) AS hit,
    SAFE.ARRAY_TRANSFORM([step],x->IF(x=1,ERROR('isolated'),x)) AS safe_values
|> EXTEND CONCAT('lambda:',CAST(step AS STRING),':',CAST(moved[OFFSET(0)].x AS STRING),',',CAST(moved[OFFSET(1)].x AS STRING),
    ':',COALESCE(SAFE.ARRAY_FIRST(pending).k,'-'),':',COALESCE(next_command.k,'-'),':',COALESCE(CAST(pos AS STRING),'-'),':',IF(hit,'yes','no'),':',CAST(cells[OFFSET(1)].x AS STRING),
    ':',IF(safe_values IS NULL,'caught','ok'),':end') AS label
|> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => label, width => 400, height => 50) AS chart
```
"#,
        &[
            "lambda:0:1,7:a:a:0:yes:2:ok:end",
            "lambda:1:0,2:b:b:1:yes:3:caught:end",
            "lambda:2:0,2:-:-:-:no:4:ok:end",
        ],
    );
}

#[test]
fn scheduled_array_groups_in_a_page() {
    check_scheduled_labels(
        r#"```{avenger-sql}
DECLARE step INT64 DEFAULT -1;
SET step = avenger.previous.step + 1 OPTIONS(every = 'frame');
FROM UNNEST([0,1]) AS i
|> EXTEND IF(i=1 AND step=1, CAST(NULL AS ARRAY<INT64>),
    ARRAY_ZIP([1,2], [step+i], transformation => (id,v) -> id+COALESCE(v,0), mode => 'PAD')) AS chunk,
    SAFE.ARRAY_ZIP([i], [step], (x,y) -> IF(x=y,ERROR('bad'),x)) AS guarded
|> AGGREGATE ARRAY_CONCAT_AGG(chunk ORDER BY i) AS joined, COUNT(guarded) AS valid_count
|> EXTEND ARRAY_DISTINCT(joined) AS items
|> EXTEND CONCAT('arrays:',FORMAT('%T',items),':', IF(ARRAY_IS_DISTINCT(joined),'unique','repeat'),':',CAST(valid_count AS STRING),':end') AS label
|> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => label, width => 400, height => 50) AS chart
```
"#,
        &[
            "arrays:[1, 2]:repeat:1:end",
            "arrays:[2]:repeat:1:end",
            "arrays:[3, 2, 4]:repeat:2:end",
        ],
    );
}

fn check_scheduled_labels(text: &str, labels: &[&str]) {
    use arrow::array::AsArray;
    use std::{collections::BTreeMap, time::Duration};
    let (_directory, root) = project();
    let graph = graph_of(&root, text);
    let clauses = BTreeMap::new();
    for (i, &label) in labels.iter().enumerate() {
        if i > 0 {
            assert!(block(
                graph.tick(Duration::from_millis(i as u64 * 16), &clauses)
            ));
        }
        let results = block(graph.run(&clauses, None));
        let rows = rows_of(results[0][0].column(0).as_binary_view().value(0));
        assert!(rows.contains(label), "{label}: {rows}");
    }
}

#[test]
fn scheduled_reduction_applies_only_this_frames_commands() {
    check_scheduled_labels(
        r#"```{avenger-sql}
DECLARE step INT64 DEFAULT -1;
DECLARE player DEFAULT STRUCT(4 AS x, 0 AS moves);
SET step = avenger.previous.step + 1 OPTIONS(every = 'frame');
SET player = ARRAY_REDUCE(
    CASE step WHEN 0 THEN [5, -2] WHEN 1 THEN ARRAY<INT64>[] ELSE [1] END,
    avenger.previous.player,
    (s, dx) -> REPLACE_FIELDS(s, LEAST(6, s.x + dx) AS x, s.moves + 1 AS moves)
) OPTIONS(every = 'frame');
FROM one_row
|> EXTEND ARRAY_REDUCE([step, NULL, 1], 0, (acc, v, i) -> acc + v + i,
    acc -> acc + player.moves, ignore_nulls => TRUE) AS score
|> EXTEND CONCAT('fold:', CAST(step AS STRING), ':', CAST(player.x AS STRING),
    ':', CAST(player.moves AS STRING), ':', CAST(score AS STRING), ':end') AS label
|> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => label, width => 400, height => 50) AS chart
```
"#,
        &["fold:0:4:2:5:end", "fold:1:4:2:6:end", "fold:2:5:3:8:end"],
    );
}

#[test]
fn a_static_host_chart_with_a_custom_tooltip_keeps_the_query_runtime_and_prunes_columns() {
    use arrow::array::AsArray;
    use avenger_query_graph::proto::ChartGraphFile;
    use datafusion::common::{ParamValues, ScalarValue};
    use std::collections::BTreeMap;

    let (_directory, root) = project();
    let text = r#"```{avenger-sql}
IMPORT MODULE avenger.tools.*;
CREATE TABLE products AS (
    FROM UNNEST([
        STRUCT('Atlas' AS product, 10.0 AS sales),
        STRUCT('Cedar', 20.0)
    ])
);
CREATE TABLE history AS (
    FROM UNNEST([
        STRUCT('Atlas' AS product, 1.0 AS day, 5.0 AS value, 100 AS unused_a, 'x' AS unused_b),
        STRUCT('Atlas', 2.0, 8.0, 200, 'y'),
        STRUCT('Cedar', 1.0, 3.0, 300, 'z'),
        STRUCT('Cedar', 2.0, 9.0, 400, 'w')
    ])
);
FROM products
|> AGGREGATE mark_bar(
    x => product,
    y => sales,
    tools => [tooltip(content => hit -> (
        FROM history
        |> WHERE product = hit.data.product
        |> AGGREGATE mark_line(x => day, y => value, width => 120, height => 60) AS chart
    ))]
) AS chart
```
"#;
    let document = root.join("tooltip.av.qmd");
    std::fs::write(&document, "").unwrap();
    let mut interactive = request(&document, text);
    interactive["interactive"] = json!(true);
    interactive["projectDir"] = json!(root);
    let (status, response) = engine(&interactive);
    assert_eq!(status, 0, "{response}");
    assert!(response.get("warnings").is_none(), "{response}");

    // Must select Library::Query and emit a .graph reference.
    let html = response["cells"][0]["outputs"][0]["data"]["text/html"]
        .as_str()
        .unwrap();
    assert!(
        html.contains("<avenger-chart ") && html.contains(" graph=\""),
        "expected graph-backed element, got: {html}"
    );
    let config = runtime_config(response["header"].as_str().unwrap());
    assert!(
        !config["worker"].is_null(),
        "expected query worker runtime for static host with custom tooltip"
    );
    let graph_name = html
        .split("graph=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let bytes = std::fs::read(root.join("_avenger/published/graphs").join(graph_name)).unwrap();

    let file = ChartGraphFile::from_bytes(&bytes).unwrap();
    assert_eq!(file.tooltips.len(), 1);
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph =
        avenger_query_graph::chart_graph::ChartGraph::decode(&bytes, &session.state()).unwrap();
    assert!(graph.has_tooltips());

    let params = ParamValues::from(vec![(
        "__tooltip_0_0".to_string(),
        ScalarValue::Utf8(Some("Atlas".to_string())),
    )]);
    let batches = block(graph.run_tooltip(0, 0, params, &BTreeMap::new()));
    let chart_bytes = batches[0].column(0).as_binary_view().value(0);
    let chart_text = rows_of(chart_bytes);
    assert!(
        chart_text.contains("5.0") && chart_text.contains("8.0"),
        "{chart_text}"
    );
    assert!(
        !chart_text.contains("3.0") && !chart_text.contains("9.0"),
        "{chart_text}"
    );
}
