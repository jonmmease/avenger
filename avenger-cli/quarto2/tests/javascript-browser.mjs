// Set ESBUILD_JS=1 to use the file example. ENGINE selects the browser.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { createServer } from "node:http";
import { readFile, cp, mkdtemp, rm, writeFile, readdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";

const repo = fileURLToPath(new URL("../../../", import.meta.url));
const binary = process.env.AVENGER || join(repo, "target/release/avenger");
const project = await mkdtemp(join(tmpdir(), "avenger-js-"));
const esbuild = process.env.ESBUILD_JS === "1";
const documentPath = join(project, esbuild ? "esbuild.av.qmd" : "shape.av.qmd");
await cp(join(repo,"examples/quarto-soccer"), project, {
  recursive: true, filter: path => !path.endsWith("node_modules") && !path.endsWith("_avenger"),
});
if (esbuild) {
  await rm(join(project, "avenger.lock"));
  await rm(join(project, "vendor"), { recursive: true });
}
const text = await readFile(documentPath, "utf8");
let report;
const server = createServer(async (req, res) => {
  try {
    const path = new URL(req.url, "http://localhost").pathname;
    if (path === "/" || path === "/report") {
      res.setHeader("Content-Type","text/html; charset=utf-8");
      return res.end(path === "/" ? "<!doctype html><body></body>" : report);
    }
    const file = resolve(project, "." + path);
    if (!file.startsWith(project + sep)) throw Error("invalid path");
    const content = await readFile(file);
    res.setHeader("Content-Type", file.endsWith(".js") ? "text/javascript" : "application/octet-stream");
    // The query worker must be able to import functions without blob URLs.
    if (file.endsWith(".js")) res.setHeader("Content-Security-Policy", "script-src 'self' 'wasm-unsafe-eval'");
    if (process.env.HTTP_GZIP && file.endsWith(".wasm.gz")) res.setHeader("Content-Encoding","gzip");
    res.end(content);
  } catch { res.writeHead(404).end(); }
});
await new Promise(done => server.listen(0, "127.0.0.1", done));
const origin = "http://127.0.0.1:" + server.address().port;
function render() {
  const input = JSON.stringify({ protocol: 2, document: documentPath, text,
    projectDir: project, interactive: true, colorSchemes: ["light"], image: {format:"svg"} });
  const env = { ...process.env, AVENGER_ALLOW_JS: "1" };
  env.AVENGER_OFFLINE = "1";
  env.AVENGER_CACHE_DIR = join(project, ".empty-cache");
  return JSON.parse(execFileSync(binary, ["quarto2-engine"], {input,env,maxBuffer:16<<20,encoding:"utf8"}));
}
let browser;
try {
  if (!esbuild) {
    const dir = join(project, "vendor/avenger/jsdelivr");
    const module = join(dir, (await readdir(dir)).find(name => name.endsWith(".esm")));
    const bytes = await readFile(module);
    await writeFile(module, Buffer.concat([bytes, Buffer.from(" ")]));
    assert.throws(() => render(), e => /vendor|integrity/i.test(String(e.stdout)));
    await writeFile(module, bytes);
  }
  const result = render();
  report = "<!doctype html><head>" + result.header + "</head><body style='max-width:760px'>" +
    result.cells.map(cell => cell.outputs[0].data["text/html"]).join("") + "</body>";
  assert(result.header,JSON.stringify(result).slice(0,1024));
  const config = JSON.parse(result.header.match(/id="avenger-runtime">([^<]+)/)[1]);
  assert(config.javascript);
  const engine = process.env.ENGINE || "chromium";
  browser = await createRequire(import.meta.url)("playwright")[engine].launch({
    channel: engine==="chromium" ? "chrome" : undefined, headless:true,
  });
  const page = await browser.newPage();
  const external = [];
  page.context().on("request", r => {
    const url = new URL(r.url());
    if (url.protocol.startsWith("http") && url.origin !== origin) external.push(r.url());
  });
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  page.on("console", m => console.log(m.text()));
  await page.goto(origin);
  const workers = [];
  page.on("worker", worker => workers.push(worker.url()));
  const sizes = await page.evaluate(async config => {
    const { createRuntime } = await import(new URL(config.runtime, location.href));
    const { javascript, ...assets } = config;
    const runtime = await createRuntime(assets);
    try {
      const url = new URL(config.graphs + "document.graph", location.href);
      // An unknown protobuf field changes the bytes but preserves the graph.
      const file = await (await fetch(url)).arrayBuffer();
      const bytes = new Uint8Array(file.byteLength + 2);
      bytes.set(new Uint8Array(file));
      bytes.set([120, 1], file.byteLength);
      const graphs = await Promise.all([runtime.openGraph(url, { javascript }), runtime.openGraph(bytes, { javascript })]);
      return graphs.map(graph => {
        const sizes = [];
        graph.onUpdate(({output,bytes}) => {sizes[output]=bytes?.length})();
        graph.close();
        return sizes;
      });
    } finally {runtime.close()}
  },config);
  assert.equal(sizes[0].length,3);
  assert(sizes[0].every(n=>n>0));
  assert.deepEqual(sizes[0],sizes[1]);
  assert.equal(workers.length, 1);
  assert.equal(new URL(workers[0]).origin, origin);
  // Chrome must exercise the page. Other engines can still check graph
  // decoding when the test host has no WebGPU adapter.
  if (!process.env.PROBE_ONLY && (engine === "chromium" ||
      await page.evaluate(async () => !!(await navigator.gpu?.requestAdapter())))) {
    await page.setViewportSize({width:840,height:1050});
    await page.goto(origin + "/report");
    await page.waitForFunction(() => {
      const charts = [...document.querySelectorAll("avenger-chart")];
      return charts.length === 3 && charts.every(chart => chart.view);
    });
    const charts = page.locator("avenger-chart");
    const controls = charts.nth(0);
    const outputs = async () => Promise.all([1, 2].map(i => charts.nth(i).screenshot()));
    async function expectMotion(before) {
      for (let i = 0; i < 40; i++) {
        const after = await outputs();
        if (after.every((image, j) => !image.equals(before[j]))) return after;
        await page.waitForTimeout(100);
      }
      assert.fail("the pitch and history should both follow playback");
    }
    // Seek to six seconds on the 460 px rail, then start the clock.
    await page.evaluate(() => new Promise(done =>
      requestAnimationFrame(() => requestAnimationFrame(() => done()))));
    const initial = await outputs();
    await controls.click({ position: { x: 280, y: 34 } });
    const sought = await expectMotion(initial);
    await controls.click({ position: { x: 236, y: 57 } });
    await expectMotion(sought);
    await controls.click({ position: { x: 236, y: 57 } });
    assert.equal(await page.locator("iframe").count(),0);
    console.log(engine, "seek and play updated the pitch and history");
  }
  console.log(engine, sizes[0]);
  assert.deepEqual(errors, []);
  assert.deepEqual(external, []);
} finally {
  await browser?.close();
  server.close();
  await rm(project,{recursive:true,force:true});
}
