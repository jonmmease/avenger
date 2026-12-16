// Exercise a published graph with the real query worker and no package cache.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import { createServer } from "node:http";
import { readFile, writeFile, readdir } from "node:fs/promises";
import { join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";

export const repo = fileURLToPath(new URL("../../../", import.meta.url));
const binary = process.env.AVENGER || join(repo, "target/release/avenger");

export async function checkDocument(project, documentPath, { outputs, tamper, playback, change, chapter, wasm }) {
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
  function render(document = documentPath, source = text) {
    const input = JSON.stringify({ protocol: 2, document, text: source,
      projectDir: project, interactive: true, colorSchemes: ["light"], image: {format:"svg"} });
    const env = { ...process.env, AVENGER_ALLOW_JS: "1" };
    if (wasm) env.AVENGER_ALLOW_WASM = "1";
    else delete env.AVENGER_ALLOW_WASM;
    env.AVENGER_OFFLINE = "1";
    env.AVENGER_CACHE_DIR = join(project, ".empty-cache");
    return JSON.parse(execFileSync(binary, ["quarto2-engine"], {input,env,maxBuffer:16<<20,encoding:"utf8"}));
  }
  let browser;
  try {
    if (tamper) {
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
    const configuration = result => JSON.parse(result.header.match(/id="avenger-runtime">([^<]+)/)[1]);
    const config = configuration(result);
    const graph = result => result.cells.map(cell => cell.outputs[0].data["text/html"])
      .join("").match(/ graph="([^"]+)"/)[1];
    const name = graph(result);
    assert(config.javascript);
    let otherGraph, otherFunctions;
    if (chapter) {
      const other = join(project, "second.av.qmd");
      await writeFile(other, chapter);
      const next = render(other, chapter);
      const second = configuration(next);
      otherGraph = graph(next);
      otherFunctions = second.javascript;
      assert.notEqual(name, otherGraph);
      for (const key of ["wasm", "glue", "runtime", "element", "views", "worker", "fonts"]) {
        assert.deepEqual(config[key], second[key]);
      }
      const a = config.javascript.functions, b = second.javascript.functions;
      const changed = Object.keys(b).filter(id => !a[id]);
      assert.equal(changed.length, 1);
      for (const [id, entry] of Object.entries(b)) {
        if (id !== changed[0]) assert.deepEqual(entry, a[id]);
      }
      const data = await readFile(join(project, b[changed[0]].url), "utf8");
      assert.equal(data.split("chapter two").length, 2, "one copy of the function body");
      assert(!next.header.includes("chapter two"));
      const root = join(project, "_avenger", "published");
      assert.deepEqual((await readdir(root)).sort(), ["assets", "functions", "graphs"]);
      for (const folder of await readdir(root)) {
        for (const file of await readdir(join(root, folder))) {
          const bytes = await readFile(join(root, folder, file));
          assert.equal(file.split(".")[0], createHash("sha256").update(bytes).digest("hex"));
        }
      }
    }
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
    const sizes = await page.evaluate(async ({config, change, name, otherGraph, otherFunctions}) => {
      const base = new URL(config.graphs, location.href);
      const { createRuntime } = await import(new URL(config.runtime, location.href));
      const { javascript, ...assets } = config;
      const runtime = await createRuntime(assets);
      try {
        const url = new URL(name, base);
        // An unknown protobuf field changes the bytes but preserves the graph.
        const file = await (await fetch(url)).arrayBuffer();
        const bytes = new Uint8Array(file.byteLength + 2);
        bytes.set(new Uint8Array(file));
        bytes.set([120, 1], file.byteLength);
        const graphs = await Promise.all([runtime.openGraph(url, { javascript }), runtime.openGraph(bytes, { javascript })]);
        if (otherGraph) {
          const otherURL = new URL(otherGraph, base);
          await runtime.openGraph(otherURL, { javascript }).then(
            () => { throw Error("accepted a graph with different function IDs"); },
            error => { if (error.message !== "graph open failed") throw error; },
          );
          // Close the second chapter before running the first chapter's functions again.
          const peer = await runtime.openGraph(otherURL, { javascript: otherFunctions });
          peer.close();
        }
        if (change) {
          // Exercise the actual query worker even without a WebGPU adapter.
          for (const graph of graphs) {
            await new Promise((resolve, reject) => {
              const timer = setTimeout(() => reject(Error("unchanged JavaScript output")), 10000);
              let initial;
              const unsubscribe = graph.onUpdate(({bytes}) => {
                if (!bytes) return;
                if (!initial) { initial = bytes; return; }
                if (bytes.length === initial.length && bytes.every((b, i) => initial[i] === b)) return;
                clearTimeout(timer);
                unsubscribe();
                resolve();
              });
              graph.change(Uint8Array.from(change));
            });
          }
        }
        return graphs.map(graph => {
          const sizes = [];
          graph.onUpdate(({output,bytes}) => {sizes[output]=bytes?.length})();
          graph.close();
          return sizes;
        });
      } finally {runtime.close()}
    },{config, change, name, otherGraph, otherFunctions});
    assert.equal(sizes[0].length,outputs);
    assert(sizes[0].every(n=>n>0));
    assert.deepEqual(sizes[0],sizes[1]);
    assert.equal(workers.length, 1);
    assert.equal(new URL(workers[0]).origin, origin);
    // Chrome must exercise the page. Other engines can still check graph
    // decoding when the test host has no WebGPU adapter.
    if (playback && !process.env.PROBE_ONLY && (engine === "chromium" ||
        await page.evaluate(async () => !!(await navigator.gpu?.requestAdapter())))) {
      await playback(page, origin, engine);
    }
    console.log(engine, sizes[0]);
    assert.deepEqual(errors, []);
    assert.deepEqual(external, []);
  } finally {
    await browser?.close();
    server.close();
  }
}
