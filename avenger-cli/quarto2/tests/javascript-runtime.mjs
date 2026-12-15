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

export async function checkDocument(project, documentPath, { outputs, tamper, playback, change, chapter }) {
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
      if (process.env.HTTP_GZIP && file.endsWith(".wasm.gz")) res.setHeader("Content-Encoding","gzip");
      res.end(content);
    } catch { res.writeHead(404).end(); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const origin = "http://127.0.0.1:" + server.address().port;
  function render(origin, document = documentPath, source = text) {
    const input = JSON.stringify({ protocol: 2, document, text: source,
      projectDir: project, interactive: true, colorSchemes: ["light"], image: {format:"svg"} });
    const env = { ...process.env, AVENGER_ALLOW_JS: "1", AVENGER_JS_PUBLISH_ORIGIN: origin };
    env.AVENGER_OFFLINE = "1";
    env.AVENGER_CACHE_DIR = join(project, ".empty-cache");
    return JSON.parse(execFileSync(binary, ["quarto2-engine"], {input,env,maxBuffer:16<<20,encoding:"utf8"}));
  }
  let browser;
  try {
    assert.throws(() => render(""), e => e.stdout?.includes("AVENGER_JS_PUBLISH_ORIGIN"));
    if (tamper) {
      const dir = join(project, "vendor/avenger/jsdelivr");
      const module = join(dir, (await readdir(dir)).find(name => name.endsWith(".esm")));
      const bytes = await readFile(module);
      await writeFile(module, Buffer.concat([bytes, Buffer.from(" ")]));
      assert.throws(() => render(origin), e => /vendor|integrity/i.test(String(e.stdout)));
      await writeFile(module, bytes);
    }
    const result = render(origin);
    report = "<!doctype html><head>" + result.header + "</head><body style='max-width:760px'>" +
      result.cells.map(cell => cell.outputs[0].data["text/html"]).join("") + "</body>";
    assert(result.header,JSON.stringify(result).slice(0,1024));
    const configuration = result => JSON.parse(result.header.match(/id="avenger-runtime">([^<]+)/)[1]);
    const config = configuration(result);
    assert(config.publication);
    if (chapter) {
      const other = join(project, "second.av.qmd");
      await writeFile(other, chapter);
      const second = configuration(render(origin, other, chapter));
      const manifest = async c => JSON.parse(await readFile(join(project, c.publication.manifest)));
      const a = await manifest(config), b = await manifest(second);
      assert.deepEqual(a.files, b.files);
      assert.deepEqual(a.fonts, b.fonts);
      assert.notEqual(a.graphs[0].path, b.graphs[0].path);
      const changed = Object.keys(b.functions).filter(id => !a.functions[id]);
      assert.equal(changed.length, 1);
      for (const [id, file] of Object.entries(b.functions)) {
        if (id !== changed[0]) assert.deepEqual(file, a.functions[id]);
      }
      const root = join(project, second.runtime);
      const data = await readFile(join(root, b.functions[changed[0]].path), "utf8");
      assert.equal(data.split("chapter two").length, 2, "one copy of the function body");
      for (const folder of ["assets", "functions", "graphs", "manifests"]) {
        for (const name of await readdir(join(root, folder))) {
          const bytes = await readFile(join(root, folder, name));
          assert.equal(name.split(".")[0], createHash("sha256").update(bytes).digest("hex"));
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
    if (tamper) {
      await page.route("**/functions/*.js", async route => {
        const bytes = Buffer.from(await (await route.fetch()).body());
        bytes[0] ^= 1;
        await route.fulfill({ body: bytes });
      });
      await assert.rejects(page.evaluate(async config => {
        const { createRuntime } = await import(new URL(config.query, new URL(config.runtime, location.href)));
        await createRuntime({ publication: config.publication });
      }, config), /publication integrity/);
      await page.unroute("**/functions/*.js");
    }
    const sizes = await page.evaluate(async ({config, change}) => {
      const base = new URL(config.runtime, location.href);
      const { createRuntime } = await import(new URL(config.query, base));
      const { publication } = config;
      const runtime = await createRuntime({publication});
      try {
        const manifest = await (await fetch(publication.manifest)).json();
        const url = new URL(manifest.graphs[0].path, base);
        const graphs = await Promise.all([runtime.openGraph(url), runtime.openGraph(url)]);
        if (document.querySelectorAll("iframe").length !== 1) throw Error("multiple supervisors");
        await graphs[0].createView(null,{fetchImages:true}).then(
          () => {throw Error("accepted image override")}, e => {if (!e.message.includes("image policy")) throw e});
        const bytes = new Uint8Array(await (await fetch(url)).arrayBuffer());
        bytes[0] ^= 1;
        await runtime.openGraph(bytes).then(() => {throw Error("accepted modified bytes")}, () => {});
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
    },{config, change});
    assert.equal(sizes[0].length,outputs);
    assert(sizes[0].every(n=>n>0));
    assert.deepEqual(sizes[0],sizes[1]);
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
