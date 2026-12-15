// Run with a release CLI and Playwright. ENGINE=firefox or webkit runs
// the same graph without requiring a WebGPU adapter.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { createServer } from "node:http";
import { readFile, cp, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";

const repo = fileURLToPath(new URL("../../../", import.meta.url));
const binary = process.env.AVENGER || join(repo, "target/release/avenger");
const project = await mkdtemp(join(tmpdir(), "avenger-js-"));
const documentPath = join(project,"shape.av.qmd");
await cp(join(repo,"examples/quarto-soccer"), project, {
  recursive: true, filter: path => !path.endsWith("node_modules") && !path.endsWith("_avenger"),
});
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
  return JSON.parse(execFileSync(binary, ["quarto2-engine"], {input,env,maxBuffer:16<<20,encoding:"utf8"}));
}
let browser;
try {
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
  page.on("pageerror", e => console.error(e.message));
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
  if (engine === "chromium" && !process.env.PROBE_ONLY) {
    await page.setViewportSize({width:840,height:1050});
    await page.goto(origin + "/report");
    await page.waitForFunction(() => {
      const charts = [...document.querySelectorAll("avenger-chart")];
      return charts.length === 3 && charts.every(chart => chart.view);
    });
    const pitch = page.locator("avenger-chart").nth(1);
    const before = await pitch.screenshot();
    // Seek into the switch of play on the first control.
    await page.mouse.click(114,37);
    await assert.doesNotReject(async () => {
      for (let i=0; i<40; i++) {
        const after = await pitch.screenshot();
        if (!before.equals(after)) return;
        await page.waitForTimeout(100);
      }
      throw Error("the pitch did not follow the slider");
    });
    assert.equal(await page.locator("iframe").count(),0);
  }
  console.log(engine, sizes[0]);
} finally {
  await browser?.close();
  server.close();
  await rm(project,{recursive:true,force:true});
}
