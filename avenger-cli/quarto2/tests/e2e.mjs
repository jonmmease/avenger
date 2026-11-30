// The extension end to end: a project in a temporary folder takes the extension by `q2 add` of
// this checkout's folder and the grammar of grammars/, and `q2 render` of the documents of
// tests/fixtures/, with `avenger` from AVENGER or PATH, writes the pages of their cells:
// report.qmd's figure, cross-reference, errors, and code, themed.qmd's chart in the light and the
// dark scheme of its themes, and interactive.qmd's charts with tools, which load the runtime of
// interactive charts once, deck.qmd's chart alone on a slide, in its figure, widgets.qmd's slider
// and the chart that reads its variable, which
// are elements of one graph of the page's larger library, dashboard.qmd's widgets in a sidebar
// and in the toolbar of a card, with a plain chart that fills a card, filled.qmd's charts that
// fill the width of the page, and static.qmd's charts, which stay images. Run with
// `node tests/e2e.mjs`.

import { execFileSync } from "node:child_process";
import { cpSync, mkdtempSync, readFileSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";

const here = dirname(fileURLToPath(import.meta.url));
const project = mkdtempSync(join(tmpdir(), "avenger-quarto2-"));
const run = (program, args) =>
  execFileSync(program, args, { cwd: project, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });

run("q2", ["add", join(here, ".."), "--no-prompt"]);
cpSync(join(here, "..", "grammars"), join(project, "_quarto", "grammars"), { recursive: true });
cpSync(join(here, "fixtures", "report.qmd"), join(project, "report.qmd"));
cpSync(join(here, "fixtures", "themed.qmd"), join(project, "themed.qmd"));
cpSync(join(here, "fixtures", "interactive.qmd"), join(project, "interactive.qmd"));
cpSync(join(here, "fixtures", "deck.qmd"), join(project, "deck.qmd"));
run("q2", ["render", "report.qmd"]);
run("q2", ["render", "themed.qmd"]);
run("q2", ["render", "interactive.qmd"]);
run("q2", ["render", "deck.qmd"]);

const page = readFileSync(join(project, "report.html"), "utf8");
// The chart's figure, its caption, and the resolved cross-reference.
assert.match(page, /<img src="report_files\/figure-html\/[^"]+\.svg"/);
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
assert.match(blocks[1], /class="hl-keyword"/);
assert.match(blocks[1], /class="hl-function"/);
const figures = readdirSync(join(project, "report_files", "figure-html"));
assert.equal(figures.filter((name) => name.endsWith(".svg")).length, 1);

// A document of a light and a dark theme: one figure, whose caption and cross-reference are its
// own, holds an image of each scheme, which the theme's toggle shows in its scheme.
const themed = readFileSync(join(project, "themed.html"), "utf8");
assert.match(themed, /quarto-color-scheme-toggle/);
const figure = themed.match(/<div id="fig-cars"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(figure, /<div class="light-content[^"]*">\s*<p><img src="themed_files\/figure-html\/[^"]+\.svg"/);
assert.match(figure, /<div class="dark-content[^"]*">\s*<p><img src="themed_files\/figure-html\/[^"]+\.svg"/);
assert.equal(figure.match(/<figcaption/g)?.length, 1);
assert.match(themed, /Figure(\s|&nbsp;|\u00a0)1/);
assert.doesNotMatch(themed, /quarto-unresolved-ref/);
// Charts with tools: each has its element and no image, the figure keeps its one caption and the
// reference to it resolves, and the page's header loads the runtime of the project's `_avenger/`
// once. An element has the room of its height before the runtime loads. A page without charts
// with tools loads nothing.
const interactive = readFileSync(join(project, "interactive.html"), "utf8");
assert.equal(interactive.match(/id="avenger-runtime"/g)?.length, 1);
assert.equal(interactive.match(/<avenger-chart /g)?.length, 2);
const interactiveFigure = interactive.match(/<div id="fig-cars"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(interactiveFigure, /<avenger-chart width="\d+" height="(\d+)" style="display: block; height: \1px">/);
assert.doesNotMatch(interactive, /<img /);
assert.match(interactive, /href="#fig-cars"/);
assert.equal(interactiveFigure.match(/<figcaption/g)?.length, 1);
assert.doesNotMatch(interactive, /quarto-unresolved-ref|requirejs|jquery/i);
assert.deepEqual(readdirSync(join(project, "_avenger")), ["runtime"]);
const config = JSON.parse(interactive.match(/id="avenger-runtime">([\s\S]*?)<\/script>/)[1].replaceAll("<\\/", "</"));
assert.equal(config.runtime, "_avenger/runtime/");
assert.equal(config.version, readFileSync(join(project, "_avenger", "runtime", "HASH"), "utf8"));
// The runtime holds both libraries, and a page whose charts run no graph loads the smaller one.
const runtime = readdirSync(join(project, "_avenger", "runtime"));
assert.ok(runtime.includes("avenger_chart_web_bg.wasm.gz"));
assert.ok(runtime.includes("avenger_query_web_bg.wasm.gz"));
assert.equal(config.library, "avenger_chart_web");
assert.doesNotMatch(page, /avenger-runtime/);
// A slide of one interactive chart has its element in its figure, with its caption.
const deck = readFileSync(join(project, "deck.html"), "utf8");
const deckFigure = deck.match(/<div id="fig-deck"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(deckFigure, /<avenger-chart width="\d+" height="\d+" style="[^"]+">/);
assert.equal(deckFigure.match(/<figcaption/g)?.length, 1);
assert.doesNotMatch(deck, /r-stretch|<img /);
// A slider that sets a variable, and a chart that reads the variable in a filter and in the option
// of a transform: both cells are elements of one graph, in the order of the cells, whose file is
// in the project's `_avenger/graphs/`, and the page loads the library that runs graphs, so the
// chart runs again in the page when the slider moves. Neither cell has an image.
cpSync(join(here, "fixtures", "widgets.qmd"), join(project, "widgets.qmd"));
run("q2", ["render", "widgets.qmd"]);
const widgets = readFileSync(join(project, "widgets.html"), "utf8");
const elements = [...widgets.matchAll(/<avenger-chart width="\d+" height="\d+" style="[^"]+"( out-width="100%")? graph="([^"]+)" output="(\d+)"><\/avenger-chart>/g)];
assert.equal(widgets.match(/<avenger-chart /g)?.length, 2);
assert.deepEqual(elements.map((element) => element[3]), ["0", "1"]);
assert.equal(elements[0][2], elements[1][2]);
// The slider alone fills the width of its container, and the chart has its natural width.
assert.deepEqual(elements.map((element) => element[1]), [' out-width="100%"', undefined]);
assert.deepEqual(readdirSync(join(project, "_avenger")).sort(), ["graphs", "runtime"]);
assert.deepEqual(readdirSync(join(project, "_avenger", "graphs")), [elements[0][2]]);
const widgetsConfig = JSON.parse(widgets.match(/id="avenger-runtime">([\s\S]*?)<\/script>/)[1].replaceAll("<\\/", "</"));
assert.equal(widgetsConfig.library, "avenger_query_web");
assert.doesNotMatch(widgets, /<img /);
const widgetsFigure = widgets.match(/<div id="fig-values"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(widgetsFigure, /<avenger-chart [^>]*output="1">/);
// A dashboard: two cells of widgets in its sidebar, a slider in the toolbar of a card, the
// card's chart, which reads the variables of all three, and a plain chart in a card of its own,
// which draws in a canvas too, since a card gives its chart its size. Each is an element of one
// graph, at its place: the sidebar holds the outputs of its cells without a cell around them,
// and the card holds the outputs of its toolbar's cell and its own. The widgets fill the widths
// of their containers.
cpSync(join(here, "fixtures", "dashboard.qmd"), join(project, "dashboard.qmd"));
run("q2", ["render", "dashboard.qmd"]);
const dashboard = readFileSync(join(project, "dashboard.html"), "utf8");
const element = /<avenger-chart width="\d+" height="\d+" style="[^"]+"( out-width="100%")? graph="([^"]+)" output="(\d+)"><\/avenger-chart>/g;
const placed = (html) => [...html.matchAll(element)].map((found) => `${found[3]}${found[1] ? " fill" : ""}`);
assert.equal(dashboard.match(/<avenger-chart /g)?.length, 5);
assert.equal(new Set([...dashboard.matchAll(element)].map((found) => found[2])).size, 1);
const sidebar = dashboard.match(/<aside[\s\S]*?<\/aside>/)?.[0] ?? "";
assert.deepEqual(placed(sidebar), ["0 fill", "1 fill"]);
assert.doesNotMatch(sidebar, /class="(?:[^"]* )?cell(?: [^"]*)?"/);
const header = dashboard.match(/<div class="card-header[\s\S]*?<div class="card-body/)?.[0] ?? "";
assert.deepEqual(placed(header), ["2 fill"]);
const body = dashboard.slice(dashboard.indexOf('<div class="card-body'), dashboard.indexOf("<aside"));
assert.deepEqual(placed(body), ["3", "4"]);
// The charts of a document whose block `avenger` sets an `out-width` fill that width: each has an
// element with the width of its cell or of the block, and no image, and a chart whose `fig-width`
// fixes its width has its image.
cpSync(join(here, "fixtures", "filled.qmd"), join(project, "filled.qmd"));
run("q2", ["render", "filled.qmd"]);
const filled = readFileSync(join(project, "filled.html"), "utf8");
assert.deepEqual(
  [...filled.matchAll(/<avenger-chart width="\d+" height="\d+" style="[^"]+" out-width="([^"]+)">/g)].map((found) => found[1]),
  ["100%", "60%"],
);
assert.equal(filled.match(/<avenger-chart /g)?.length, 2);
assert.equal(filled.match(/<img src="filled_files\/figure-html\/[^"]+\.svg"/g)?.length, 1);
const filledFigure = filled.match(/<div id="fig-values"[\s\S]*?<\/figure>/)?.[0] ?? "";
assert.match(filledFigure, /<avenger-chart [^>]*out-width="100%">/);
assert.equal(filledFigure.match(/<figcaption/g)?.length, 1);
const filledConfig = JSON.parse(filled.match(/id="avenger-runtime">([\s\S]*?)<\/script>/)[1].replaceAll("<\\/", "</"));
assert.equal(filledConfig.library, "avenger_chart_web");
// A static document keeps a chart with tools and an `out-width` an image, and loads no runtime.
cpSync(join(here, "fixtures", "static.qmd"), join(project, "static.qmd"));
run("q2", ["render", "static.qmd"]);
const fixed = readFileSync(join(project, "static.html"), "utf8");
assert.doesNotMatch(fixed, /avenger-runtime|<avenger-chart /);
assert.match(fixed, /<img src="static_files\/figure-html\/[^"]+\.svg"[^>]*style="width:60%"/);
console.log(`ok: ${project}`);
