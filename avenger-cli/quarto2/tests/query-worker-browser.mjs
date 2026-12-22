// Run after tests/e2e.mjs. Pass its printed project directory, then
// baseline (old CLI), source (overlay this checkout), or packaged (new CLI).
// Playwright is a test environment dependency. Use ENGINE=firefox or webkit
// and PROBE_ONLY=1 to exercise the worker without a GPU.
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { basename, extname, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { gunzipSync } from "node:zlib";

const [directory, mode = "packaged"] = process.argv.slice(2);
assert.ok(directory && ["baseline", "source", "packaged"].includes(mode));
const project = resolve(directory);
const repo = fileURLToPath(new URL("../../../", import.meta.url));
const widgets = await readFile(resolve(project, "widgets.av.html"), "utf8");
const config = JSON.parse(widgets.match(/id="avenger-runtime">([\s\S]*?)<\/script>/)[1]);
const sources = new Map([
  [config.element, "avenger-chart-web/element/avenger-chart.js"],
  [config.views, "avenger-chart-web/element/avenger-views.js"],
  [config.runtime, "avenger-query-web/runtime/avenger-query.js"],
  [config.worker, "avenger-query-web/runtime/avenger-query-worker.js"],
]);
const engine = process.env.ENGINE || "chromium";
const playwright = createRequire(import.meta.url)("playwright");

const server = createServer(async (req, res) => {
  try {
    const path = decodeURIComponent(new URL(req.url, "http://localhost").pathname);
    const name = basename(path);
    let file = resolve(project, "." + path);
    if (!file.startsWith(project + sep)) throw Error();
    if (path === "/fixtures/" + name) {
      file = resolve(repo, "avenger-query-graph/tests/baselines/chart_graph", name);
    } else if (mode === "source" && sources.has(path.slice(1))) {
      file = resolve(repo, sources.get(path.slice(1)));
    }
    const type = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".wasm": "application/wasm" };
    const body = path === "/probe.html" ? "<!doctype html>" :
      path + ".gz" === "/" + config.wasm ? gunzipSync(await readFile(file + ".gz")) : await readFile(file);
    res.writeHead(200, { "Content-Type": type[extname(path)] || "application/octet-stream" });
    res.end(body);
  } catch {
    res.writeHead(404).end();
  }
});

await new Promise((done) => server.listen(0, "127.0.0.1", done));
const base = "http://127.0.0.1:" + server.address().port;
let browser;
try {
  browser = await playwright[engine].launch({
    channel: engine === "chromium" ? "chrome" : undefined,
    headless: !process.env.HEADED,
  });
  console.log(mode, engine, browser.version());
  if (mode !== "baseline") {
    for (const gzip of [true, false]) {
      const page = await browser.newPage();
      page.setDefaultTimeout(30000);
      await page.goto(base + "/probe.html");
      const result = await page.evaluate(probe, { config, gzip });
      assert.deepEqual(result, [true, true, true, true, true, true, true]);
      console.log("worker ok", gzip ? "gzip streaming" : "plain bytes");
      await page.close();
    }
  }
  if (!process.env.PROBE_ONLY) {
    for (const name of ["interactive", "widgets", "frames", "crossfilter"]) await report(name);
    if (mode === "packaged") {
      await report("signal");
      await report("layout");
      await report("dropdown");
    }
    if (process.env.STRESS) {
      await report("flights");
      await report("heavy");
    }
    if (mode !== "baseline") {
      await standalone();
      await twoGraphs();
      await streamFailure();
      await blocked();
    }
  }
} finally {
  await browser?.close();
  server.close();
}

async function probe({ config, gzip }) {
  const get = async (path) => new Uint8Array(await (await fetch(path)).arrayBuffer());
  const glue = new URL(config.glue, location.href).href;
  const wasm = config.wasm.slice(0, -3);
  const module = gzip
    ? await WebAssembly.compileStreaming(new Response(
        (await fetch(wasm + ".gz")).body.pipeThrough(new DecompressionStream("gzip")),
        { headers: { "Content-Type": "application/wasm" } }))
    : await WebAssembly.compile(await get(wasm));
  const lib = await import(glue);
  await lib.default({ module_or_path: module });
  if ("ChartGraph" in lib) throw Error("unexpected public graph");
  try {
    new lib.WorkerGraph(await get("/fixtures/bars.graph"));
    throw Error("graph ran on the page");
  } catch (e) {
    if (!e.message.includes("dedicated worker")) throw e;
  }
  const worker = new Worker(config.worker, { type: "module" });
  let sequence = 0;
  function send(kind, id, data = {}) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(Error("worker timed out")), 20000);
      worker.onerror = (e) => reject(Error(e.message));
      worker.onmessage = ({ data }) => {
        clearTimeout(timer);
        if (data.fatal || data.sequence !== sequence) reject(Error(JSON.stringify(data)));
        else resolve(data);
      };
      worker.postMessage({ version: 2, kind, id, sequence: ++sequence, ...data },
        data.bytes ? [data.bytes.buffer] : []);
    });
  }
  await send("init", undefined, { module, glue });
  const equal = (a, b) => a === b || (a?.length === b?.length && a.every((v, i) => b[i] === v));
  const results = [];
  const outputs = { bars: 1, bins: 5, events: 3, steps: 1, counter: 1, restyle: 3 };
  for (const [id, count] of Object.entries(outputs)) {
    const bytes = await get("/fixtures/" + id + ".graph");
    const open = await send("open", id, { bytes });
    results.push(!bytes.byteLength && !open.failed && open.outputs?.length === count &&
      open.outputs.every(([index, chart], i) => index === i && (id === "steps" ? chart === null : chart?.length > 0)) &&
      open.readsEvents === (id === "events") &&
      (id !== "restyle" || (open.writes.includes("b") && open.state?.length > 0)));
  }
  const invalid = await send("open", "bad", { bytes: new Uint8Array([0]) });
  let step;
  for (const at of [5000, 6000, 7000]) step = await send("step", "counter", { at, frames: [], inputs: [] });
  results.push(invalid.failed === "open" && step.next === 8000 &&
    equal(step.outputs[0][1], await get("/fixtures/counter-2.chart")));
  worker.terminate();
  return results;
}

// The dashboard has two stops, the filter switch and the list of origins.
// Exercise real page entry and exit as well as two keydowns in one JS turn.
async function checkTabOrder(page) {
  const canvas = page.locator("avenger-chart canvas").first();
  await canvas.evaluate(el => {
    const before = document.createElement("button");
    const after = document.createElement("button");
    before.id = "before-chart";
    after.id = "after-chart";
    el.before(before);
    el.after(after);
    before.focus();
  });
  for (const [key, end] of [["Tab", "after-chart"], ["Shift+Tab", "before-chart"]]) {
    for (let stop = 0; stop < 2; stop++) {
      await page.keyboard.press(key);
      assert.ok(await canvas.evaluate(el => el === document.activeElement));
    }
    await page.keyboard.press(key);
    assert.equal(await page.evaluate(() => document.activeElement.id), end);
  }
  await page.keyboard.press("Tab");
  const kept = await canvas.evaluate(el => [1, 2].map(() => {
    const init = { key: "Tab", code: "Tab", bubbles: true, cancelable: true };
    const canceled = !el.dispatchEvent(new KeyboardEvent("keydown", init));
    el.dispatchEvent(new KeyboardEvent("keyup", init));
    return canceled;
  }));
  assert.deepEqual(kept, [true, false]);
  await page.keyboard.press("Tab");
  await page.keyboard.press("Escape");
  assert.ok(await canvas.evaluate(el => el === document.activeElement));
  await page.locator("#before-chart, #after-chart").evaluateAll(nodes => nodes.forEach(n => n.remove()));
}

async function report(name) {
  const page = await browser.newPage({
    viewport: { width: 1100, height: 1200 },
    deviceScaleFactor: name === "signal" ? 1.25 : 1,
  });
  const requests = [];
  page.on("request", req => requests.push(new URL(req.url())));
  page.on("pageerror", console.error);
  page.on("console", msg => { if (msg.text().includes("avenger-chart:")) console.log(msg.text()); });
  const graph = name !== "interactive";
  const threaded = graph && mode !== "baseline";
  await page.addInitScript((graph) => {
    window.changes = window.posts = window.draws = window.frames = window.replies = 0;
    window.errors = [];
    addEventListener("avenger-graph-error", e => errors.push(e.detail));
    addEventListener("avenger-change", () => changes++);
    requestAnimationFrame(function frame() { frames++; requestAnimationFrame(frame); });
    if (!graph) {
      window.Worker = undefined;
      return;
    }
    // Stop one completed update before the element receives it.
    window.Worker = class extends Worker {
      constructor(...args) {
        super(...args);
        this.addEventListener("message", event => {
          window.replies++;
          if (window.hold && event.data.kind === "step" && event.data.outputs?.length) {
            event.stopImmediatePropagation();
            window.release = () => {
              window.hold = false;
              this.onmessage(event);
            };
          }
        });
      }
      postMessage(...args) { posts++; super.postMessage(...args); }
    };
  }, graph);
  await page.goto(base + "/" + name + ".av.html");
  await page.waitForFunction(() => document.querySelector("avenger-chart") &&
    [...document.querySelectorAll("avenger-chart")].every(el => el.drawn));
  const start = await page.evaluate(() => {
    const charts = [...document.querySelectorAll("avenger-chart")];
    for (const el of charts) {
      const set = el.view.setChart.bind(el.view);
      el.updates = 0;
      el.view.setChart = (...args) => { draws++; el.updates++; return set(...args); };
    }
    return { ms: Math.round(performance.now()) };
  });
  assert.equal(page.workers().length, Number(threaded));
  if (mode !== "baseline") {
    const assets = requests.filter(u => u.pathname.startsWith("/_avenger/published/assets/"));
    assert.equal(assets.filter(u => u.pathname.endsWith(".wasm.gz")).length, 1);
    for (const url of [config.runtime, config.worker]) {
      assert.equal(assets.filter(u => u.pathname === "/" + url).length, Number(threaded));
    }
    assert.ok(assets.every(u => !u.search));
  }
  assert.equal(requests.filter(u => u.pathname.endsWith(".graph")).length, Number(graph));
  if (name === "layout") {
    await checkTabOrder(page);
    // Choose Europe in Grid, then keep it selected through a column and back.
    const chart = page.locator("avenger-chart").first();
    // The SQL component writes a graph variable. The second output counts
    // the matching origins, so a focus or hover repaint cannot pass this check.
    const count = () => page.locator("avenger-chart").nth(1)
      .evaluate(async el => Array.from(await el.chartBytes()));
    const initial = await count();
    await chart.locator("canvas").click({ position: { x: 22, y: 60 } });
    await page.waitForFunction(() =>
      document.querySelectorAll("avenger-chart")[1].updates > 0 && posts === replies);
    const selected = await count();
    assert.notDeepEqual(selected, initial);
    const before = await page.evaluate(() => posts);
    for (const width of [480, 1100]) {
      await page.setViewportSize({ width, height: 1200 });
      await page.waitForFunction(narrow =>
        (document.querySelector("avenger-chart canvas").width < 600) === narrow, width < 600);
      assert.deepEqual(await count(), selected);
      assert.equal(await page.evaluate(() => posts), before);
    }
  }
  if (name === "signal") {
    const charts = page.locator("avenger-chart canvas");
    const before = await page.evaluate(() => ({ posts, width: document.querySelector("avenger-chart canvas").width }));
    await page.setViewportSize({ width: 480, height: 1200 });
    await page.waitForFunction(width => document.querySelector("avenger-chart canvas").width < width, before.width);
    const size = await charts.first().evaluate(c => [c.width, c.clientWidth * devicePixelRatio]);
    assert.ok(Math.abs(size[0] - size[1]) <= 1, `unexpected drawing buffer width: ${size}`);
    // Reflow uses the labels in the chart itself, without another worker request.
    assert.equal(await page.evaluate(() => posts), before.posts);
    const hosted = charts.first();
    await hosted.scrollIntoViewIfNeeded();
    const plot = await hosted.boundingBox();
    // Toggle Cursor, then drag each player. Both must update the shared playfield.
    await page.mouse.click(plot.x + 53, plot.y + 205);
    await page.waitForFunction(() => document.querySelector("avenger-chart").updates > 0);
    for (const [i, rail] of [hosted, charts.nth(1)].entries()) {
      await rail.scrollIntoViewIfNeeded();
      const { x, y, width, height } = await rail.boundingBox();
      const previous = await page.evaluate(() => [...document.querySelectorAll("avenger-chart")].map(el => el.updates));
      // At this width the hosted rail shares a row with the first checkbox.
      const line = y + (i === 0 ? 210 : height / 2);
      await page.mouse.move(x + width * 0.68, line);
      await page.mouse.down();
      await page.mouse.move(x + width * 0.8, line, { steps: 4 });
      await page.mouse.up();
      await page.waitForFunction(({ previous, i }) => {
        const charts = document.querySelectorAll("avenger-chart");
        return charts[i].updates > previous[i] && charts[2].updates > previous[2];
      }, { previous, i });
    }
  }
  if (name === "dropdown") {
    const fields = page.locator("avenger-chart canvas");
    const active = label => page.waitForFunction(text => {
      const field = document.querySelector('canvas[aria-expanded="true"]');
      return field && document.getElementById(field.getAttribute("aria-activedescendant"))?.textContent === text;
    }, label);
    await fields.first().evaluate(canvas => {
      canvas.setAttribute("aria-labelledby", "chart-title");
      canvas.setAttribute("aria-describedby", "chart-description");
    });
    const attributes = canvas => ["role", "aria-label", "aria-labelledby", "aria-describedby", "aria-controls", "aria-expanded", "aria-activedescendant"].map(k => canvas.getAttribute(k));
    const original = await fields.first().evaluate(attributes);
    await fields.first().click({ position: { x: 65, y: 50 } });
    await active("New York");
    assert.equal(await fields.first().getAttribute("aria-labelledby"), null);
    assert.equal(await fields.first().getAttribute("aria-describedby"), null);
    assert.equal(await page.locator('[role=option][aria-selected=true]').textContent(), "New York");
    await page.keyboard.press("ArrowDown");
    await active("Seattle");
    assert.equal(await fields.first().getAttribute("aria-label"), "Destination");
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => document.querySelector('canvas[aria-description="Seattle"]'));
    await fields.last().click({ position: { x: 65, y: 18 } });
    await page.keyboard.press("End");
    await active("100");
    await page.waitForFunction(role => document.querySelector("avenger-chart canvas").getAttribute("role") === role, original[0]);
    assert.deepEqual(await fields.first().evaluate(attributes), original);
    assert.equal(await fields.last().getAttribute("aria-label"), "n");
    assert.ok(await page.locator("[role=option]").count() < 20);
    await page.keyboard.press("Escape");
    await page.waitForFunction(() => !document.querySelector('[aria-expanded=true]'));
    assert.equal(await fields.last().getAttribute("aria-description"), "1");
    assert.equal(await fields.last().getAttribute("aria-activedescendant"), null);
  }
  if (name === "frames") await page.waitForFunction(() => draws >= 10);
  const slider = name === "widgets" || name === "heavy";
  if (name === "crossfilter" || name === "flights" || slider) {
    const hold = threaded && name === "crossfilter";
    await page.evaluate(value => { window.hold = value; }, hold);
    const { x, y, width, height } = await page.locator("avenger-chart canvas").first().boundingBox();
    const move = (part, steps = 1) => page.mouse.move(x + part * width, y + height * (slider ? 0.70 : 0.5), { steps });
    await move(slider ? 0.22 : 0.32);
    await page.mouse.down();
    await move(0.55, 6);
    if (hold) {
      await page.waitForFunction(() => window.release);
      const before = await page.evaluate(() => ({ changes, posts, frames }));
      await move(0.74, 10);
      await page.waitForFunction(b => changes > b.changes && frames > b.frames + 1, before);
      await page.evaluate(() => {
        const button = document.createElement("button");
        button.textContent = "Click";
        button.style.cssText = "position:fixed;top:5px;left:5px;z-index:10000";
        button.onclick = () => window.clicked = true;
        document.body.append(button);
      });
      await page.mouse.up();
      await page.getByRole("button", { name: "Click", exact: true }).click();
      assert.ok(await page.evaluate(b => window.clicked && posts === b.posts && draws === 0, before));
      await page.evaluate(() => release());
      await page.waitForFunction(() => draws >= 4);
    } else if (threaded && name === "heavy") {
      // Keep dragging and scroll the document during a real re-binning query.
      await page.waitForFunction(() => posts > replies);
      const before = await page.evaluate(() => {
        document.body.style.minHeight = "300vh";
        return { changes, frames, replies };
      });
      await move(0.75, 10);
      await page.mouse.up();
      await page.mouse.move(10, 50);
      await page.mouse.wheel(0, 100);
      await page.waitForFunction(b => scrollY && changes > b.changes && frames > b.frames, before);
      assert.equal(await page.evaluate(() => replies), before.replies);
      await page.waitForFunction(() => draws && posts === replies);
    } else {
      await page.mouse.up();
      await page.waitForFunction(() => changes && draws);
    }
  }
  assert.deepEqual(await page.evaluate(() => errors), []);
  if (threaded) assert.equal(await page.locator("avenger-chart script").count(), 0);
  console.log(name, start.ms, "ms", await page.evaluate(() => ({ changes, draws, frames, posts })));
  await page.close();
}

// Import only the public module. The probe server supplies the plain Wasm
// file that the standalone build emits, alongside Quarto's gzip version.
async function standalone() {
  const page = await browser.newPage();
  await page.goto(base + "/probe.html");
  const initial = await page.evaluate(async config => {
    const { createRuntime } = await import(new URL(config.runtime, location.href));
    const host = await createRuntime(config);
    const html = await (await fetch("widgets.av.html")).text();
    const widgets = new DOMParser().parseFromString(html, "text/html");
    const elements = [...widgets.querySelectorAll("avenger-chart")];
    const graph = await host.openGraph(config.graphs + elements[0].getAttribute("graph"));
    const updates = [];
    graph.onUpdate(({ output, bytes }) => updates.push([output, bytes?.length]));
    const views = await Promise.all(elements.map(el => {
      const canvas = document.body.appendChild(document.createElement("canvas"));
      canvas.style.cssText = "display:block;width:" + el.getAttribute("width") +
        "px;height:" + el.getAttribute("height") + "px";
      return graph.createView(canvas, { output: Number(el.getAttribute("output")) });
    }));
    window.standalone = { host, graph, views, updates };
    return updates;
  }, config);
  assert.equal(initial.length, 2);
  assert.ok(initial.every(([, size]) => size > 0));
  assert.equal(page.workers().length, 1);
  assert.equal(await page.evaluate(() => !!customElements.get("avenger-chart")), false);
  await page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
  const { x, y, width, height } = await page.locator("canvas").first().boundingBox();
  await page.mouse.move(x + width * 0.22, y + height * 0.7);
  await page.mouse.down();
  await page.mouse.move(x + width * 0.65, y + height * 0.7, { steps: 6 });
  await page.mouse.up();
  await page.waitForFunction(() => standalone.updates.slice(2).some(([output, size]) => output === 1 && size));
  const stopped = page.workers()[0].waitForEvent("close");
  await page.evaluate(() => standalone.host.close());
  await stopped;
  console.log("standalone linked views ok");
  await page.close();
}

async function twoGraphs() {
  const page = await browser.newPage();
  await page.goto(base + "/frames.av.html");
  await page.waitForFunction(() => document.querySelector("avenger-chart")?.drawn);
  // The two outputs of a second graph join a running frame session.
  await page.evaluate(async () => {
    const html = await (await fetch("widgets.av.html")).text();
    const widgets = new DOMParser().parseFromString(html, "text/html");
    document.body.prepend(...widgets.querySelectorAll("avenger-chart"));
  });
  await page.waitForFunction(() => {
    const charts = [...document.querySelectorAll("avenger-chart")];
    return charts.length === 3 && charts.every(el => el.drawn);
  });
  assert.equal(page.workers().length, 1);
  assert.equal(await page.evaluate(() => new Set(
    [...document.querySelectorAll("avenger-chart")].map(el => el.group),
  ).size), 2);
  await page.close();
}

// The two components share one document. A bad conversion in the first producer
// reports once. The second component merges live presses with completed
// matches. Wait for each press to publish before sending its release.
async function streamFailure() {
  const page = await browser.newPage();
  const diagnostics = [];
  page.on("console", message => {
    if (message.text().includes("Event stream broken.presses failed")) diagnostics.push(message.text());
  });
  await page.addInitScript(() => {
    window.streamWarnings = [];
    window.updates = [];
    window.Worker = class extends Worker {
      constructor(...args) {
        super(...args);
        this.addEventListener("message", ({ data }) => {
          if (data.kind !== "step") return;
          streamWarnings.push(...data.warnings);
          for (const [index] of data.outputs ?? []) updates.push(index);
        });
      }
    };
  });
  await page.goto(base + "/streams.av.html");
  await page.waitForFunction(() => {
    const charts = [...document.querySelectorAll("avenger-chart")];
    return charts.length === 2 && charts.every(el => el.drawn);
  });
  const canvas = page.locator("avenger-chart canvas").last();
  await canvas.hover();
  for (const n of [1, 3]) {
    await page.mouse.down();
    await page.waitForFunction(n => updates.length >= n, n);
    await page.mouse.up();
    await page.waitForFunction(n => updates.length > n, n);
  }
  await page.waitForFunction(() => streamWarnings.includes("stream"));
  assert.deepEqual(await page.evaluate(() => updates), [1, 1, 1, 1]);
  const warnings = await page.evaluate(() => streamWarnings);
  assert.deepEqual(warnings, ["stream"]);
  assert.equal(diagnostics.length, 1);
  await page.close();
}

async function blocked() {
  const page = await browser.newPage();
  await page.addInitScript(() => {
    window.Worker = class { constructor() { throw Error("blocked"); } };
    addEventListener("avenger-graph-error", e => window.failure = e.detail);
  });
  await page.goto(base + "/widgets.av.html");
  await page.waitForFunction(() => window.failure);
  assert.equal(await page.evaluate(() => failure.recoverable), false);
  assert.equal(await page.locator("avenger-chart canvas").count(), 0);
  await page.close();
}
