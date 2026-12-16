// Run with ENGINE=chromium, firefox or webkit. Set HTTP_GZIP=1 to
// exercise HTTP decoding in place of raw .gz file downloads.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { createServer } from "node:http";
import { appendFile, cp, copyFile, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { join, resolve, sep } from "node:path";
import { tmpdir } from "node:os";
import { execFileSync } from "node:child_process";
import { repo } from "./javascript-runtime.mjs";

const root = await mkdtemp(join(tmpdir(), "avenger-wasm-"));
let project = join(root, "umap");
const binary = process.env.AVENGER || join(repo, "target/release/avenger");
const engine = process.env.ENGINE || "chromium";
let browser, html;
const server = createServer(async (req, res) => {
  try {
    if (req.url === "/favicon.ico") return res.writeHead(204).end();
    if (req.url === "/") return res.end("<!doctype html>");
    if (req.url === "/report") {
      res.setHeader("Content-Type", "text/html");
      return res.end(html);
    }
    const file = resolve(project, "." + new URL(req.url, "http://localhost").pathname);
    if (!file.startsWith(project + sep)) throw Error("path");
    const data = await readFile(file);
    if (file.endsWith(".js")) res.setHeader("Content-Type", "text/javascript");
    if (file.endsWith(".wasm.gz") && process.env.HTTP_GZIP) res.setHeader("Content-Encoding", "gzip");
    if (file.endsWith(".js")) {
      // Count guest calls only on the test server.
      return res.end(
        data
          .toString()
          .replace(
            "return e.av_call(address)",
            "globalThis.fits=(globalThis.fits||0)+1;return e.av_call(address)",
          ),
      );
    }
    res.end(data);
  } catch {
    res.writeHead(404).end();
  }
});

async function changed(before, target) {
  for (let i = 0; i < 40; i++) {
    const after = await target.screenshot();
    if (!after.equals(before)) return after;
    await target.page().waitForTimeout(50);
  }
  assert.fail("the linked chart should change");
}

async function render(name, source, { publish = true, javascript = true } = {}) {
  const document = join(project, name + ".av.qmd");
  if (source) await writeFile(document, source);
  const text = await readFile(document, "utf8");
  const input = JSON.stringify({
    protocol: 2,
    document,
    text,
    projectDir: publish ? project : undefined,
    interactive: true,
    colorSchemes: ["light"],
    image: { format: "svg" },
  });
  const env = { ...process.env, AVENGER_ALLOW_WASM: "1", AVENGER_ALLOW_JS: "1", AVENGER_OFFLINE: "1" };
  if (!javascript) delete env.AVENGER_ALLOW_JS;
  const result = JSON.parse(
    execFileSync(binary, ["quarto2-engine"], { input, env, encoding: "utf8", maxBuffer: 32 << 20 }),
  );
  if (!publish) return result;
  assert(result.header, JSON.stringify(result).slice(0, 500));
  const config = JSON.parse(result.header.match(/id="avenger-runtime">([^<]+)/)[1]);
  const elements = result.cells.flatMap((c) => c.outputs.map((o) => o.data["text/html"])).join("");
  return {
    config,
    html: "<!doctype html>" + result.header + "<body>" + elements + "</body>",
    name: elements.match(/ graph="([^"]+)"/)?.[1],
  };
}

try {
  await cp(join(repo, "examples/quarto-umap"), project, {
    recursive: true,
    filter: (path) => !path.endsWith("_avenger") && !path.endsWith("/guest"),
  });
  for (const name of ["square", "squares", "partition", "borrow"]) {
    await copyFile(join(repo, "avenger-wasm-guest/fixtures", name, name + ".wasm"), join(project, name + ".wasm"));
  }
  // A valid, large custom section exercises project loading, publication and the worker.
  // Its ULEB128 size includes one byte for the empty name.
  await appendFile(join(project, "square.wasm"), Buffer.concat([
    Buffer.from([0, 0x81, 0x80, 0x80, 0x04, 0]), Buffer.alloc(8 << 20),
  ]));
  await writeFile(join(project, "invalid.wasm"), Uint8Array.of(1, 2, 3));
  await writeFile(join(project, "math.mjs"), "export function increment(x){return x+1} export const twice = x => 2*x;");
  const example = (code) =>
    [
      "```{avenger-sql}",
      "DECLARE enabled BOOL DEFAULT TRUE;",
      "IMPORT MODULE avenger.controls.*;",
      "CREATE FUNCTION identity_w(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'borrow.wasm';",
      "CREATE FUNCTION square_w(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'square.wasm';",
      "CREATE AGGREGATE FUNCTION total_w(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'squares.wasm';",
      "CREATE FUNCTION pair_w(x ARRAY<FLOAT64>, k INT64 NOT AGGREGATE) OVER w RETURNS STRUCT<x FLOAT64,y FLOAT64> LANGUAGE wasm AS FILE 'partition.wasm';",
      "CREATE FUNCTION cube_w(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm OPTIONS(entry_point='cube') AS FILE 'squares.wasm';",
      "CREATE FUNCTION increment(x FLOAT64) RETURNS FLOAT64 LANGUAGE js OPTIONS(entry_point='increment') AS FILE 'math.mjs';",
      "CREATE FUNCTION twice(x FLOAT64) RETURNS FLOAT64 LANGUAGE js OPTIONS(entry_point='twice') AS FILE 'math.mjs';",
      "FROM UNNEST([2.0]) AS x",
      "|> EXTEND identity_w(IF(enabled, x, " + code + ")) AS v",
      "|> AGGREGATE total_w(cube_w(square_w(v))) AS y",
      "|> EXTEND pair_w([y],2) OVER (ORDER BY y) AS point",
      "|> AGGREGATE hconcat(checkbox(&enabled), mark_symbol(x=>y, y=>twice(increment(point.y)), size=>point.x)) AS chart",
      "```",
      "",
    ].join("\n");
  const good = await render("mixed", example("3.0"));
  const trap = await render("trap", example("-4.0"));
  const loop = await render("loop", example("-3.0"));
  const fixed = await render("fixed");
  assert.equal(fixed.config.graphBindings, undefined);
  const still = await render("fixed", undefined, { publish: false });
  assert(!still.header && still.cells.every((c) => c.outputs[0].data["image/svg+xml"]));
  await assert.rejects(render("refit", undefined, { publish: false }), (e) =>
    /publication directory/.test(String(e.stdout)),
  );
  const live = await render("refit");
  html = live.html;
  assert.equal(live.config.javascript, undefined);
  assert.equal(good.config.javascript, undefined);
  const bindings = good.config.graphBindings[good.name];
  for (const [group, count, files] of [[bindings.wasm, 5, 4], [bindings.javascript, 2, 1]]) {
    const entries = Object.values(group.functions);
    assert.equal(entries.length, count);
    assert.equal(new Set(entries.map(f => f.url)).size, files);
  }
  for (const { url } of Object.values(live.config.graphBindings[live.name].wasm.functions)) {
    const stored = await readFile(join(project, url));
    assert(url.endsWith(createHash("sha256").update(stored).digest("hex") + ".wasm.gz"));
  }
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  const origin = "http://127.0.0.1:" + server.address().port;
  browser = await createRequire(import.meta.url)("playwright")[engine].launch({
    channel: engine === "chromium" ? "chrome" : undefined,
    headless: process.env.HEADED !== "1",
    ...(engine === "firefox" && { firefoxUserPrefs: { "dom.webgpu.enabled": true } }),
  });
  const page = await browser.newPage({ viewport: { width: 900, height: 950 } });
  page.on("console", (m) => console.log(m.text().slice(0, 200)));
  page.on("pageerror", (e) => console.error(e.message));
  await page.goto(origin);
  const painted = () => page.evaluate(
    () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))),
  );
  const change = Array.from(await readFile(new URL("./javascript-disabled.bin", import.meta.url)));
  const phases = await page.evaluate(
    async ({ good, trap, loop, live, change }) => {
      const { createRuntime } = await import(new URL(good.config.runtime, location.href));
      const errors = [];
      const runtime = await createRuntime({
        ...good.config,
        wasmStepTimeout: 3000,
        onError: (e) => errors.push(e.phase),
      });
      const open = ({ config, name }) =>
        runtime.openGraph(new URL(name, new URL(config.graphs, location.href)), config.graphBindings[name]);
      const wait = async (condition) => {
        for (let i = 0; i < 500; i++) {
          if (condition()) return;
          await new Promise((r) => setTimeout(r, 20));
        }
        throw Error("worker timeout " + JSON.stringify(errors));
      };
      try {
        const peer = await open(good);
        const umap = await open(live);
        umap.close();
        for (const url of ["missing.wasm", "invalid.wasm"]) {
          const invalid = structuredClone(good);
          Object.values(invalid.config.graphBindings[good.name].wasm.functions)[0].url = url;
          await open(invalid).then(
            () => {
              throw Error("accepted " + url);
            },
            () => {},
          );
        }
        const bad = await open(trap);
        bad.change(Uint8Array.from(change));
        await wait(() => errors.includes("wasm"));
        let before,
          changed = false;
        peer.onUpdate(({ bytes }) => {
          if (!before) before = bytes;
          else changed ||= bytes.length !== before.length || bytes.some((b, i) => b !== before[i]);
        });
        peer.change(Uint8Array.from(change));
        await wait(() => changed);
        const stuck = await open(loop);
        stuck.change(Uint8Array.from(change));
        // The stuck graph and its surviving peer share one terminated worker.
        await wait(() => errors.filter((phase) => phase === "wasm-timeout").length === 2);
        try {
          peer.change(Uint8Array.from(change));
          throw Error("worker resumed");
        } catch (e) {
          if (!e.message.includes("wasm-timeout")) throw e;
        }
        return errors;
      } finally {
        runtime.close();
      }
    },
    { good, trap, loop, live, change },
  );
  assert.deepEqual(phases, ["wasm", "wasm-timeout", "wasm-timeout"]);
  console.log(engine, phases);
  if (engine === "chromium") {
    await page.goto(origin + "/report");
    await page.waitForFunction(() => {
      const charts = [...document.querySelectorAll("avenger-chart")];
      return charts.length === 3 && charts.every((c) => c.view);
    });
    const charts = page.locator("avenger-chart");
    const controls = charts.nth(1);
    const map = charts.nth(2);
    const workers = page.workers();
    assert.equal(workers.length, 1);
    const calls = () => workers[0].evaluate(() => globalThis.fits || 0);
    const drag = async (target, left, right) => {
      const { x, y } = await target.boundingBox();
      await page.mouse.move(x + left, y + 75);
      await page.mouse.down();
      await page.mouse.move(x + right, y + 75, { steps: 8 });
      await page.mouse.up();
      await page.mouse.move(740, 740);
    };
    await painted();
    const initial = await map.screenshot();
    assert.equal(await calls(), 0);
    await drag(charts.first(), 44, 62);
    const small = await changed(initial, map);
    await controls.click({ position: { x: 52, y: 18 } });
    await page.mouse.move(740, 740);
    await page.waitForTimeout(150);
    assert.equal(await calls(), 0);
    await drag(charts.first(), 90, 205);
    const brushed = await changed(small, map);
    assert.equal(await calls(), 0);
    await controls.click({ position: { x: 52, y: 18 } });
    const fit = await changed(brushed, map);
    assert.equal(await calls(), 1);
    await drag(map, 150, 175);
    const panned = await changed(fit, map);
    await map.hover({ position: { x: 160, y: 75 } });
    await page.mouse.wheel(0, -120);
    await page.mouse.move(740, 740);
    await changed(panned, map);
    assert.equal(await calls(), 1);
    await controls.click({ position: { x: 162, y: 18 } });
    for (let i = 0; i < 40 && (await calls()) === 1; i++) await page.waitForTimeout(50);
    assert.equal(await calls(), 2);
    await page.mouse.move(740, 740);
    // The bill-length brush survives reset, but the map axes must refit.
    for (let i = 0; i < 40; i++) {
      if ((await map.screenshot()).equals(brushed)) break;
      if (i === 39) assert.fail("reset should restore the full map and axis domains");
      await page.waitForTimeout(50);
    }
    console.log("UMAP only ran on refit and reset");
  }
  // Serve the C example from its own project with only Wasm execution enabled.
  await page.goto(origin);
  project = join(root, "graphviz");
  await cp(join(repo, "examples/quarto-graphviz"), project, {
    recursive: true,
    filter: (path) => !path.endsWith("_avenger") && !path.endsWith("/guest"),
  });
  const report = await render("pipeline", undefined, { javascript: false });
  const graph = report.config.graphBindings[report.name];
  assert.equal(graph.javascript, undefined);
  assert.equal(Object.keys(graph.wasm.functions).length, 1);
  // Run the real topology change even when a headless browser has no WebGPU adapter.
  await page.evaluate(async ({ config, name, change }) => {
    const { createRuntime } = await import(new URL(config.runtime, location.href));
    const runtime = await createRuntime(config);
    const peer = await runtime.openGraph(new URL(name, new URL(config.graphs, location.href)),
      config.graphBindings[name]);
    try {
      await new Promise((resolve, reject) => {
        const timeout = setTimeout(() => reject(Error("no Graphviz update")), 10000);
        let first;
        peer.onUpdate(({ bytes }) => {
          if (!first) first = bytes;
          else if (first.length !== bytes.length || first.some((v, i) => v !== bytes[i])) {
            clearTimeout(timeout);
            resolve();
          }
        });
        peer.change(Uint8Array.from(change));
      });
    } finally {
      peer.close();
    }
  }, { config: report.config, name: report.name, change });
  assert.equal(await page.workers()[0].evaluate(() => globalThis.fits), 1);
  console.log("Graphviz recomputed the layout in the worker");
  if (await page.evaluate(async () => Boolean(await navigator.gpu?.requestAdapter()))) {
    html = report.html;
    await page.goto(origin + "/report");
    await page.waitForFunction(() => {
      const charts = [...document.querySelectorAll("avenger-chart")];
      return charts.length === 2 && charts.every((c) => c.view);
    });
    const charts = page.locator("avenger-chart");
    const diagram = charts.nth(1);
    await painted();
    const workers = page.workers();
    assert.equal(workers.length, 1);
    const calls = () => workers[0].evaluate(() => globalThis.fits || 0);
    const initial = await diagram.screenshot();
    assert.equal(await calls(), 0);
    await diagram.click({ position: { x: 220, y: 141 } });
    await page.mouse.move(800, 800);
    const selected = await changed(initial, diagram);
    assert.equal(await calls(), 0);
    await charts.first().click({ position: { x: 10, y: 11 } });
    await page.mouse.move(800, 800);
    await changed(selected, diagram);
    assert.equal(await calls(), 1);
    console.log("Graphviz ran only when the prerequisites changed");
  } else {
    assert.notEqual(engine, "chromium", "Chromium requires WebGPU for the report test");
    console.warn(engine, "skipped Graphviz clicks because WebGPU is unavailable");
  }
} finally {
  await browser?.close();
  server.close();
  await rm(root, { recursive: true, force: true });
}
