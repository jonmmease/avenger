// The extension end to end: a project in a temporary folder takes the extension by `q2 add` of
// this checkout's folder and the grammar of grammars/, and `q2 render` of the documents of
// tests/fixtures/, with `avenger` from AVENGER or PATH, writes the pages of their cells: the
// static report.av.qmd's figure, cross-reference, errors, and code, the static themed.av.qmd's chart in
// the light and the dark scheme of its themes, and interactive.av.qmd's charts, which load the
// runtime of the charts once, deck.av.qmd's chart alone on a slide, in its figure, widgets.av.qmd's slider
// and the chart that reads its variable, which
// are elements of one graph of the page's larger library, crossfilter.av.qmd's three histograms
// whose boxes filter each other, dashboard.av.qmd's widgets in a sidebar
// and in the toolbar of a card, with a plain chart that fills a card, filled.av.qmd's charts at the
// widths of their cells and of their document, maps.av.qmd's map, and static.av.qmd's charts, which are
// images. Run with
// `node tests/e2e.mjs`.

import { execFileSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";
import assert from "node:assert/strict";

const here = dirname(fileURLToPath(import.meta.url));
const project = mkdtempSync(join(tmpdir(), "avenger-quarto2-"));
let env = process.env;
if (
  !process.env.AVENGER_QUARTO2_RUNTIME_DIR &&
  !process.env.STRESS &&
  !existsSync(join(here, "../../../target/quarto2-runtime/avenger_chart_web_bg.wasm.gz"))
) {
  const stubRuntime = join(project, ".stub-runtime");
  mkdirSync(stubRuntime, { recursive: true });
  writeFileSync(join(stubRuntime, "avenger_chart_web.js"), "export default async function () {};\n");
  writeFileSync(join(stubRuntime, "avenger_chart_web_bg.wasm.gz"), gzipSync("avenger-chart-web-stub"));
  writeFileSync(join(stubRuntime, "avenger_query_web.js"), "export default async function () {};\n// query\n");
  writeFileSync(join(stubRuntime, "avenger_query_web_bg.wasm.gz"), gzipSync("avenger-query-web-stub"));
  env = { ...process.env, AVENGER_QUARTO2_RUNTIME_DIR: stubRuntime };
}
const run = (program, args) =>
  execFileSync(program, args, { cwd: project, env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });

writeFileSync(join(project, "avenger.toml"), "");
run("q2", ["add", join(here, ".."), "--no-prompt"]);
cpSync(join(here, "..", "grammars"), join(project, "_quarto", "grammars"), { recursive: true });
cpSync(join(here, "fixtures", "report.av.qmd"), join(project, "report.av.qmd"));
cpSync(join(here, "fixtures", "themed.av.qmd"), join(project, "themed.av.qmd"));
cpSync(join(here, "fixtures", "interactive.av.qmd"), join(project, "interactive.av.qmd"));
cpSync(join(here, "fixtures", "deck.av.qmd"), join(project, "deck.av.qmd"));
run("q2", ["render", "report.av.qmd"]);
run("q2", ["render", "themed.av.qmd"]);
run("q2", ["render", "interactive.av.qmd"]);
run("q2", ["render", "deck.av.qmd"]);

const page = readFileSync(join(project, "report.av.html"), "utf8");
// The chart's figure, its caption, and the resolved cross-reference.
assert.match(page, /<img src="report.av_files\/figure-html\/[^"]+\.svg"/);
assert.match(page, /Figure(\s|&nbsp;|\u00a0)1/);
assert.match(page, /Cars by origin/);
assert.doesNotMatch(page, /quarto-unresolved-ref/);
// The failing cell, with `error: true`, shows its error, and `echo: false` hides its code.
assert.match(page, /Unrecognized name: nope/);
// The echoed code of each cell, a highlighted `<code>` of the class `avenger-sql`, as written and
// as text.
const blocks = [...page.matchAll(/<code class="[^"]*\bavenger-sql\b[^"]*">([\s\S]*?)<\/code>/g)].map(
  (m) => m[1],
);
const text = (html) => html.replace(/<[^>]+>/g, "");
assert.ok(!blocks.some((block) => text(block).includes("nope")), "the code of an `echo: false` cell");
// The grammar of avenger-sql highlights the echoed code.
for (const word of ["IF", "CASE", "WHEN", "END"]) {
  assert.ok(blocks[1].includes(`class="hl-keyword">${word}<`), blocks[1]);
}
assert.match(blocks[1], /class="hl-function"/);
const figures = readdirSync(join(project, "report.av_files", "figure-html"));
assert.equal(figures.filter((name) => name.endsWith(".svg")).length, 1);

// A document of a light and a dark theme: one figure, whose caption and cross-reference are its
// own, holds an image of each scheme, which the theme's toggle shows in its scheme.
const themed = readFileSync(join(project, "themed.av.html"), "utf8");
assert.match(themed, /quarto-color-scheme-toggle/);
const figure = themed.match(/<div id="fig-cars"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(figure, /<div class="light-content[^"]*">\s*<p><img src="themed.av_files\/figure-html\/[^"]+\.svg"/);
assert.match(figure, /<div class="dark-content[^"]*">\s*<p><img src="themed.av_files\/figure-html\/[^"]+\.svg"/);
assert.equal(figure.match(/<figcaption/g)?.length, 1);
assert.match(themed, /Figure(\s|&nbsp;|\u00a0)1/);
assert.doesNotMatch(themed, /quarto-unresolved-ref/);
// Charts of a page: each has its element and no image, the figure keeps its one caption and the
// reference to it resolves, and the page's header loads the runtime of the project's `_avenger/`
// once. An element has the room of its height before the runtime loads, and takes the width of
// the page. A static page loads nothing.
const interactive = readFileSync(join(project, "interactive.av.html"), "utf8");
assert.equal(interactive.match(/id="avenger-runtime"/g)?.length, 1);
assert.equal(interactive.match(/<avenger-chart /g)?.length, 2);
const interactiveFigure = interactive.match(/<div id="fig-cars"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(interactiveFigure, /<avenger-chart width="\d+" height="(\d+)" style="display: block; height: \1px" out-width="100%">/);
assert.doesNotMatch(interactive, /<img /);
assert.match(interactive, /href="#fig-cars"/);
assert.equal(interactiveFigure.match(/<figcaption/g)?.length, 1);
assert.doesNotMatch(interactive, /quarto-unresolved-ref|requirejs|jquery/i);
const baseline = process.argv.includes("--baseline");
const config = JSON.parse(interactive.match(/id="avenger-runtime">([\s\S]*?)<\/script>/)[1]);
if (!baseline) {
  assert.equal(config.worker, undefined);
  assert.match(config.wasm, /^_avenger\/published\/assets\/[a-f0-9]{64}\.wasm\.gz$/);
  const assets = readdirSync(join(project, "_avenger", "published", "assets"));
  assert.equal(assets.filter(name => name.endsWith(".wasm.gz")).length, 1);
}
assert.doesNotMatch(page, /avenger-runtime/);
// A slide of one interactive chart has its element in its figure, with its caption.
const deck = readFileSync(join(project, "deck.av.html"), "utf8");
const deckFigure = deck.match(/<div id="fig-deck"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(deckFigure, /<avenger-chart width="\d+" height="\d+" style="[^"]+" out-width="100%">/);
assert.equal(deckFigure.match(/<figcaption/g)?.length, 1);
assert.doesNotMatch(deck, /r-stretch|<img /);
// A slider that sets a variable, and a chart that reads the variable in a filter and in the option
// of a transform: both cells are elements of one graph, in the order of the cells, whose file is
// in the project's `_avenger/published/graphs/`, and the page loads the library that runs graphs, so the
// chart runs again in the page when the slider moves. Neither cell has an image.
cpSync(join(here, "fixtures", "widgets.av.qmd"), join(project, "widgets.av.qmd"));
run("q2", ["render", "widgets.av.qmd"]);
const widgets = readFileSync(join(project, "widgets.av.html"), "utf8");
const elements = [...widgets.matchAll(/<avenger-chart width="\d+" height="\d+" style="[^"]+" out-width="100%" graph="([^"]+)" output="(\d+)"><\/avenger-chart>/g)];
assert.equal(widgets.match(/<avenger-chart /g)?.length, 2);
assert.deepEqual(elements.map((element) => element[2]), ["0", "1"]);
assert.equal(elements[0][1], elements[1][1]);
const widgetsConfig = JSON.parse(widgets.match(/id="avenger-runtime">([\s\S]*?)<\/script>/)[1].replaceAll("<\\/", "</"));
if (!baseline) {
  assert.ok(widgetsConfig.worker);
  assert.notEqual(config.wasm, widgetsConfig.wasm);
  assert.deepEqual(config.fonts, widgetsConfig.fonts);
  assert.deepEqual(readdirSync(join(project, widgetsConfig.graphs)), [elements[0][1]]);
}
assert.doesNotMatch(widgets, /<img /);
const widgetsFigure = widgets.match(/<div id="fig-values"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(widgetsFigure, /<avenger-chart [^>]*output="1">/);
// The first dropdown has groups and an unavailable option. The second has
// a hidden caption and more choices than will fit in its viewport.
const destinations = readFileSync(join(here, "../../../examples/dropdown/destinations.av.sql"), "utf8");
writeFileSync(join(project, "dropdown.av.qmd"), [
  "---", "title: Dropdown", "---", "",
  "```{avenger-sql}", "#| echo: false", destinations, "```", "",
  "```{avenger-sql}", "#| echo: false",
  "DECLARE n INT64 DEFAULT 1 WITH STREAM;",
  "FROM UNNEST(GENERATE_ARRAY(1, 100)) AS v",
  "|> AGGREGATE layout(dropdown(n, &n, v, title => '', id => 'count'),text_box(CAST(airport AS STRING)),flex_direction => 'column', gap => 12) AS chart",
  "```",
].join("\n"));
run("q2", ["render", "dropdown.av.qmd"]);

// A cross-filter: three histograms whose boxes filter each other are elements of one graph, which
// the page's larger library runs, with the selection that their boxes write.
cpSync(join(here, "fixtures", "crossfilter.av.qmd"), join(project, "crossfilter.av.qmd"));
run("q2", ["render", "crossfilter.av.qmd"]);
const crossfilter = readFileSync(join(project, "crossfilter.av.html"), "utf8");
const filtered = [...crossfilter.matchAll(/<avenger-chart [^>]*graph="([^"]+)" output="(\d+)"><\/avenger-chart>/g)];
assert.deepEqual(filtered.map((element) => element[2]), ["0", "1", "2"]);
assert.equal(new Set(filtered.map((element) => element[1])).size, 1);
const crossfilterConfig = JSON.parse(crossfilter.match(/id="avenger-runtime">([\s\S]*?)<\/script>/)[1].replaceAll("<\\/", "</"));
if (!baseline) assert.equal(crossfilterConfig.worker, widgetsConfig.worker);
assert.doesNotMatch(crossfilter, /<img /);
// A dashboard: two cells of widgets in its sidebar, a slider in the toolbar of a card, the
// card's chart, which reads the variables of all three, and a plain chart in a card of its own,
// which draws in a canvas too, since a card gives its chart its size. Each is an element of one
// graph, at its place: the sidebar holds the outputs of its cells without a cell around them,
// and the card holds the outputs of its toolbar's cell and its own.
cpSync(join(here, "fixtures", "dashboard.av.qmd"), join(project, "dashboard.av.qmd"));
run("q2", ["render", "dashboard.av.qmd"]);
const dashboard = readFileSync(join(project, "dashboard.av.html"), "utf8");
const element = /<avenger-chart width="\d+" height="\d+" style="[^"]+" out-width="100%" graph="([^"]+)" output="(\d+)"><\/avenger-chart>/g;
const placed = (html) => [...html.matchAll(element)].map((found) => found[2]);
assert.equal(dashboard.match(/<avenger-chart /g)?.length, 5);
assert.equal(new Set([...dashboard.matchAll(element)].map((found) => found[1])).size, 1);
const sidebar = dashboard.match(/<aside[\s\S]*?<\/aside>/)?.[0] ?? "";
assert.deepEqual(placed(sidebar), ["0", "1"]);
assert.doesNotMatch(sidebar, /class="(?:[^"]* )?cell(?: [^"]*)?"/);
const header = dashboard.match(/<div class="card-header[\s\S]*?<div class="card-body/)?.[0] ?? "";
assert.deepEqual(placed(header), ["2"]);
const body = dashboard.slice(dashboard.indexOf('<div class="card-body'), dashboard.indexOf("<aside"));
assert.deepEqual(placed(body), ["3", "4"]);
// The charts of a document whose block `avenger` sets an `out-width` take that width: each has an
// element with the width of its cell or of the block, and no image, and a chart whose `fig-width`
// fixes its width has an element of that width.
cpSync(join(here, "fixtures", "filled.av.qmd"), join(project, "filled.av.qmd"));
run("q2", ["render", "filled.av.qmd"]);
const filled = readFileSync(join(project, "filled.av.html"), "utf8");
assert.deepEqual(
  [...filled.matchAll(/<avenger-chart width="\d+" height="\d+" style="[^"]+" ([^>]+)>/g)].map((found) => found[1]),
  ['out-width="80%"', 'out-width="60%"', 'fixed="width"'],
);
assert.equal(filled.match(/<avenger-chart /g)?.length, 3);
assert.doesNotMatch(filled, /<img /);
const filledFigure = filled.match(/<div id="fig-values"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(filledFigure, /<avenger-chart [^>]*out-width="80%">/);
assert.equal(filledFigure.match(/<figcaption/g)?.length, 1);
const filledConfig = JSON.parse(filled.match(/id="avenger-runtime">([\s\S]*?)<\/script>/)[1].replaceAll("<\\/", "</"));
if (!baseline) assert.equal(filledConfig.wasm, config.wasm);
// A map draws in the page too: its chart has its element in its figure, and no image.
cpSync(join(here, "fixtures", "maps.av.qmd"), join(project, "maps.av.qmd"));
run("q2", ["render", "maps.av.qmd"]);
const maps = readFileSync(join(project, "maps.av.html"), "utf8");
const mapFigure = maps.match(/<div id="fig-cities"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(mapFigure, /<avenger-chart [^>]*out-width="100%">/);
assert.equal(mapFigure.match(/<figcaption/g)?.length, 1);
assert.doesNotMatch(maps, /<img /);
assert.match(maps, /id="avenger-runtime"/);
// A static document shows a chart with tools and an `out-width` as an image, and loads no runtime.
cpSync(join(here, "fixtures", "static.av.qmd"), join(project, "static.av.qmd"));
run("q2", ["render", "static.av.qmd"]);
const fixed = readFileSync(join(project, "static.av.html"), "utf8");
assert.doesNotMatch(fixed, /avenger-runtime|<avenger-chart /);
assert.match(fixed, /<img src="static.av_files\/figure-html\/[^"]+\.svg"[^>]*style="width:60%"/);
cpSync(join(here, "fixtures", "frames.av.qmd"), join(project, "frames.av.qmd"));
run("q2", ["render", "frames.av.qmd"]);
assert.match(readFileSync(join(project, "frames.av.html"), "utf8"), /<avenger-chart [^>]*graph="/);
if (!baseline) {
  cpSync(join(here, "fixtures", "streams.av.qmd"), join(project, "streams.av.qmd"));
  run("q2", ["render", "streams.av.qmd"]);
  const streams = readFileSync(join(project, "streams.av.html"), "utf8");
  const readers = [...streams.matchAll(/<avenger-chart [^>]*graph="([^"]+)" output="(\d+)"/g)];
  assert.deepEqual(readers.map(m => m[2]), ["0", "1"]);
  assert.equal(readers[0][1], readers[1][1]);
}

if (!baseline) {
  const canvas = join(here, "../../../examples/canvas");
  cpSync(join(canvas, "modules"), join(project, "modules"), { recursive: true });
  cpSync(join(canvas, "reports/signal.av.qmd"), join(project, "signal.av.qmd"));
  run("q2", ["render", "signal.av.qmd"]);
  const signal = readFileSync(join(project, "signal.av.html"), "utf8");
  assert.equal(signal.match(/<avenger-chart [^>]*graph="/g)?.length, 4);
  cpSync(join(canvas, "styles"), join(project, "styles"), { recursive: true });
  const layout = readFileSync(join(canvas, "dashboard.av.sql"), "utf8");
  // Read the dashboard filters in a second output so the page bakes a shared graph.
  const count = "FROM UNNEST(['Europe', 'Japan', 'USA']) AS origin " +
    "|> WHERE NOT enabled OR origins IS NULL OR origin IN UNNEST(origins) " +
    "|> AGGREGATE text_box(COUNT(*)) AS chart;";
  writeFileSync(join(project, "layout.av.qmd"),
    [layout, count].map(sql => ["```{avenger-sql}", "#| echo: false", sql, "```", ""].join("\n")).join("\n"));
  run("q2", ["render", "layout.av.qmd"]);
  const responsive = readFileSync(join(project, "layout.av.html"), "utf8");
  assert.equal(responsive.match(/<avenger-chart [^>]*graph="/g)?.length, 2);
}
// Optional large reports for the browser responsiveness check.
if (process.env.STRESS) {
  const example = join(here, "../../../examples/quarto-crossfilter");
  const parquet = readFileSync(join(example, "data/flights/flights-1m.parquet"));
  assert.equal(parquet.subarray(0, 4).toString(), "PAR1", "fetch the flights data with Git LFS");
  for (const dir of ["data", "modules"]) cpSync(join(example, dir), join(project, dir), { recursive: true });
  cpSync(join(example, "reports/flights.av.qmd"), join(project, "flights.av.qmd"));
  const slider = readFileSync(join(project, "widgets.av.qmd"), "utf8");
  writeFileSync(join(project, "heavy.av.qmd"), slider.replace("1, 200)", "1, 1500000)"));
  for (const name of ["flights", "heavy"]) run("q2", ["render", name + ".av.qmd"]);
}
// Check the actual resources of a nested page after q2 copies them into its output tree.
writeFileSync(join(project, "_quarto.yml"), 'project:\n  type: default\n  output-dir: _output\n  resources: ["_avenger/**"]\n');
mkdirSync(join(project, "reports"));
mkdirSync(join(project, "images", "logos"), { recursive: true });
const logo = '<svg xmlns="http://www.w3.org/2000/svg" width="5" height="5"><circle r="4"/></svg>';
writeFileSync(join(project, "images", "logos", "a.svg"), logo);
writeFileSync(join(project, "images", "logos", "later #1%.SVG"), logo);
writeFileSync(join(project, "reports", "logos.av.qmd"),
  "```{avenger-sql}\nFROM UNNEST([1]) AS x |> AGGREGATE mark_image(x => x, y => x, image => 'logos/a.svg') AS chart\n```\n");
run("q2", ["render", "reports/logos.av.qmd"]);
const reports = join(project, "_output", "reports");
const logos = readFileSync(join(reports, "logos.av.html"), "utf8");
const settings = JSON.parse(logos.match(/id="avenger-runtime">([\s\S]*?)<\/script>/)[1]);
if (!baseline) for (const key of ["glue", "element", "views"]) {
  assert.deepEqual(readFileSync(join(reports, settings[key])), readFileSync(join(project, config[key])));
}
assert.match(settings.imageBaseUrl, /^\.\.\/_avenger\/images\/[^/]+\/$/);
for (const name of ["a.svg", "later #1%.SVG"]) {
  assert.equal(readFileSync(join(reports, settings.imageBaseUrl, "logos", name), "utf8"), logo);
}
console.log(`ok: ${project}`);
