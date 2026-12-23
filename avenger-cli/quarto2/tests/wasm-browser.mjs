// Run with ENGINE=chromium, firefox or webkit. Set HTTP_GZIP=1 to
// exercise HTTP decoding in place of raw .gz file downloads.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { createServer } from "node:http";
import { copyFile, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { join, resolve, sep } from "node:path";
import { tmpdir } from "node:os";
import { execFileSync } from "node:child_process";
import { repo } from "./javascript-runtime.mjs";

const project = await mkdtemp(join(tmpdir(), "avenger-wasm-"));
const binary = process.env.AVENGER || join(repo, "target/release/avenger");
const engine = process.env.ENGINE || "chromium";
let browser, html;
const requests = [];
let holdCore;
const stalled = new Promise((resolve) => {
  holdCore = resolve;
});
const server = createServer(async (req, res) => {
  try {
    if (req.url === "/favicon.ico") return res.writeHead(204).end();
    if (req.url === "/") return res.end("<!doctype html>");
    if (req.url === "/report") {
      res.setHeader("Content-Type", "text/html");
      return res.end(html);
    }
    const file = resolve(
      project,
      "." + new URL(req.url, "http://localhost").pathname,
    );
    if (!file.startsWith(project + sep)) throw Error("path");
    requests.push(req.url);
    if (
      holdCore &&
      req.url.includes("/functions/") &&
      req.url.endsWith(".wasm.gz")
    ) {
      holdCore();
      holdCore = undefined;
      return;
    }
    const data = await readFile(file);
    if (file.endsWith(".js")) res.setHeader("Content-Type", "text/javascript");
    if (file.endsWith(".wasm.gz") && process.env.HTTP_GZIP)
      res.setHeader("Content-Encoding", "gzip");
    res.end(data);
  } catch {
    res.writeHead(404).end();
  }
});

async function render(name, source, publish = true) {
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
  const env = {
    ...process.env,
    AVENGER_ALLOW_WASM: "1",
    AVENGER_ALLOW_JS: "1",
    AVENGER_OFFLINE: "1",
  };
  const result = JSON.parse(
    execFileSync(binary, ["quarto2-engine"], {
      input,
      env,
      encoding: "utf8",
      maxBuffer: 32 << 20,
    }),
  );
  if (!publish) return result;
  assert(result.header, JSON.stringify(result).slice(0, 500));
  const config = JSON.parse(
    result.header.match(/id="avenger-runtime">([^<]+)/)[1],
  );
  const elements = result.cells
    .flatMap((c) => c.outputs.map((o) => o.data["text/html"]))
    .join("");
  return {
    config,
    html: "<!doctype html>" + result.header + "<body>" + elements + "</body>",
    name: elements.match(/ graph="([^"]+)"/)?.[1],
  };
}

try {
  await writeFile(join(project, "avenger.toml"), "");
  await copyFile(
    join(repo, "avenger-sql-wasm-functions-interface/tests/fixtures/demo.wasm"),
    join(project, "demo.wasm"),
  );
  await copyFile(join(repo, "examples/wasm-umap/functions/table.wasm"), join(project, "table.wasm"));
  const source = [
    "```{avenger-sql}",
    "IMPORT MODULE avenger.controls.*;",
    "DECLARE enabled BOOL DEFAULT TRUE WITH STREAM;",
    "CREATE FUNCTION square(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm",
    "OPTIONS(entry_point='avenger:demo/functions#square') AS FILE 'demo.wasm';",
    "CREATE AGGREGATE FUNCTION total(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'demo.wasm';",
    "CREATE FUNCTION increment(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS 'return x+1';",
    "CREATE TABLE FUNCTION series(k INT64) RETURNS TABLE<n INT64> LANGUAGE wasm",
    "OPTIONS(entry_point='avenger:neighbors/operations#series') AS FILE 'table.wasm';",
    "CREATE TABLE FUNCTION lift_values(src ANY TABLE, a COLUMN<INT64> OF src)",
    "RETURNS TABLE<x FLOAT64> LANGUAGE js AS 'const offset=2; export default (src,a) => ({columns:{x:a.toArray().map(i=>Number(i)+offset)}})';",
    "FROM series(IF(enabled,2,1)) |> CALL lift_values(n)",
    "|> AGGREGATE total(square(IF(enabled, x, 1.0))) AS y",
    "|> AGGREGATE hconcat(checkbox(enabled, &enabled), mark_symbol(x=>y,y=>increment(y))) AS chart",
    "```",
    "",
  ].join("\n");
  const { config, name, html: report } = await render("mixed", source);
  html = report;
  const binding = config.graphBindings[name];
  assert.equal(Object.keys(binding.wasm.functions).length, 3);
  assert.equal(Object.keys(binding.wasm.components).length, 2);
  const component = Object.values(binding.wasm.components)[0];
  const cores = Object.values(component.cores);
  assert.deepEqual(cores.map((core) => core.memories), [1]);
  assert.match(cores[0].url, /\.wasm\.gz$/);
  assert.match(component.url, /\.js$/);
  const again = await render("second", source);
  assert.deepEqual(again.config.graphBindings[again.name], binding);

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const origin = "http://127.0.0.1:" + server.address().port;
  browser = await createRequire(import.meta.url)("playwright")[engine].launch({
    channel: engine === "chromium" ? "chrome" : undefined,
    headless: true,
  });
  const page = await browser.newPage();
  page.on("pageerror", (e) => console.error(e.message));
  await page.goto(origin);

  await page.evaluate(
    async ({ config, name }) => {
      const { createRuntime } = await import(
        new URL(config.runtime, location.href)
      );
      const runtime = await createRuntime(config);
      globalThis.handle = runtime;
      const bad = structuredClone(config.graphBindings[name]);
      Object.values(bad.wasm.functions)[0].definition.name = "changed";
      try {
        await runtime.openGraph(
          new URL(name, new URL(config.graphs, location.href)),
          bad,
        );
      } catch {
        return;
      }
      throw Error("Accepted a mismatched definition");
    },
    { config, name },
  );
  assert(!requests.some((path) => path.includes("/functions/")));
  // Disconnect one view during a core fetch. The next graph needs the
  // same URL and must be able to load without waiting out a timeout.
  await page.evaluate(
    async ({ config, name }) => {
      const { createClient } = await import(
        new URL(config.runtime, location.href)
      );
      const client = await createClient(config);
      const connect = () =>
        client.connect(
          new URL(name, new URL(config.graphs, location.href)),
          config.graphBindings[name],
          () => {},
          () => {},
        );
      const first = connect();
      first.loaded.catch(() => {});
      globalThis.cancelLoad = async () => {
        const second = connect();
        first.close();
        await second.loaded;
        second.close();
        client.close();
      };
    },
    { config, name },
  );
  await Promise.race([
    stalled,
    new Promise((_, reject) => {
      setTimeout(() => reject(Error("Expected a core request")), 20000).unref();
    }),
  ]);
  await page.evaluate(() => globalThis.cancelLoad());
  await page.evaluate(
    async ({ config, name }) => {
      const runtime = globalThis.handle;
      const url = new URL(name, new URL(config.graphs, location.href));
      try {
        for (let i = 0; i < 2; i++) {
          const g = await runtime.openGraph(url, config.graphBindings[name]);
          g.close();
        }
      } finally {
        runtime.close();
      }
    },
    { config, name },
  );
  console.log(engine, "ran the mixed graph twice");
  if (
    await page.evaluate(async () => !!(await navigator.gpu?.requestAdapter()))
  ) {
    await page.goto(origin + "/report");
    await page.waitForFunction(
      () => document.querySelector("avenger-chart")?.view,
    );
    assert.equal(page.workers().length, 1);
    console.log(engine, "drew the mixed report");
  } else {
    console.log(engine, "no WebGPU adapter for drawing");
  }
} finally {
  await browser?.close();
  server.close();
  await rm(project, { recursive: true, force: true });
}
