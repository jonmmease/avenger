// Run after build-workers.sh with the path of the packaged SQL directory.
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { createServer } = require("node:http");
const assert = require("node:assert/strict");
const { once } = require("node:events");
const playwright = require("playwright");

async function check() {
  const dir = process.argv[2];
  const flights = join(__dirname, "../../examples/quarto-crossfilter/data/flights/flights-1m.parquet");
  const server = createServer(({ url }, response) => {
    if (url === "/") return response.end('<!doctype html><link rel="icon" href="data:,"><input type="file">');
    if (!/^\/[a-z_-]+\.(mjs|js|wasm)$/.test(url)) return response.writeHead(404).end();
    response.setHeader("Content-Type", url.endsWith(".wasm") ? "application/wasm" : "text/javascript");
    response.end(readFileSync(join(dir, url.slice(1))));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");

  let browser;
  try {
    const engine = process.env.ENGINE || "chromium";
    browser = await playwright[engine].launch(engine === "chromium" ? { channel: "chrome" } : {});
    const page = await browser.newPage();
    page.on("pageerror", console.error);
    page.on("console", m => { if (m.type() === "error") console.error(m.text()); });
    await page.goto("http://127.0.0.1:" + server.address().port);
    await page.setInputFiles("input", flights);
    const canvas = join(__dirname, "../../examples/canvas");
    const size = await page.evaluate(async ({ source, transport }) => {
      const { openProject } = await import("/client.mjs");
      const [file] = document.querySelector("input").files;
      const path = "charts/test.av.sql";
      const probe = "charts/edit.av.sql";
      const text = "IMPORT MODULE sources.*; FROM flights |> IF TRUE THEN (|> AGGREGATE SUM(DISTANCE) AS n) ELSE (|> SELECT absent) |> CASE WHEN FALSE THEN (|> WHERE FALSE) WHEN n IS NULL THEN (|> WHERE FALSE) END |> AGGREGATE mark_text(text => CAST(n AS STRING)) AS chart";
      const project = await openProject("sales", {
        "avenger.toml": "",
        "data/flights.parquet": new Uint8Array(await file.arrayBuffer()),
        "modules/sources.av.sql": "MODULE sources; CREATE PUBLIC EXTERNAL TABLE flights OPTIONS (format = 'PARQUET', uris = ['flights.parquet']);",
        [path]: text,
        [probe]: "FROM UNNEST([1]) AS n |> SELECT n",
      }, { onError: e => console.error(String(e)) });
      if (document.querySelectorAll("iframe").length !== 2) throw Error("Expected separate worker frames");

      const cancelled = project.charts(path).then(() => false, e => e.name === "AbortError");
      await project.setText(probe, "FROM (");
      if (!(await project.language("diagnostics", probe)).length) throw Error("Missing syntax error");
      if (!(await cancelled)) throw Error("Stale preview");

      const stale = project.charts(path).then(() => false, e => e.name === "AbortError");
      const [chart] = await project.charts(path);
      if (!(await stale)) throw Error("An obsolete preview survived replacement");
      if (!(await project.language("hover", path, text.indexOf("SUM") + 1))) throw Error("Missing hover");

      const guard = await project.language("completions", path, text.indexOf("TRUE"));
      if (!guard.items.some(i => i.label === "TRUE") || guard.items.some(i => i.label === "DISTANCE"))
        throw Error("Static IF guard completions");
      const errors = await project.language("diagnostics", path);
      if (errors.length) throw Error(JSON.stringify(errors));

      const restart = project.restartLanguage();
      const completion = await project.language("completions", path, text.indexOf("DISTANCE"));
      await restart;
      if (!completion?.items.some(item => item.label === "AIR_TIME")) throw Error("Lost schema");
      if (!(await project.language("diagnostics", probe)).length) throw Error("Lost changes");

      const signatureSql = "CREATE FUNCTION f(x STRING DEFAULT '⚽🦀', y INT64 DEFAULT 1 OPTIONS(description='The number.')) AS (y); FROM one_row |> SELECT f(y => 2) AS value";
      await project.setText(probe, signatureSql);
      const help = await project.language("signatureHelp", probe, signatureSql.indexOf("=> 2") + 3);
      const form = help.signatures[help.active_signature];
      const param = form.parameters[form.active_parameter];
      if (param.documentation !== "The number." || form.label.slice(param.start, param.end) !== "y: INT64 DEFAULT 1")
        throw Error("Incorrect signature parameter");

      const selector = "IMPORT MODULE sources.*; CREATE TABLE FUNCTION pick(src ANY TABLE, field COLUMN OF src) AS (FROM src |> SELECT field); FROM flights |> CALL pick(DISTANCE)";
      await project.setText(probe, selector);
      const fields = await project.language("completions", probe, selector.indexOf("DISTANCE"));
      if (!fields.items.some(item => item.label === "AIR_TIME")) throw Error("Missing selector completion");

      await project.restartQuery();
      await project.setText(path, text.replace("DISTANCE", "AIR_TIME"));
      if (!(await project.charts(path))[0]?.length) throw Error("The next preview failed");
      project.close();

      const player = "hosted-player.av.sql";
      const controls = await openProject("canvas", {
        "avenger.toml": "",
        "modules/transport.av.sql": transport,
        [player]: source,
      });
      const playerErrors = await controls.language("diagnostics", player);
      if (playerErrors.length) throw Error(JSON.stringify(playerErrors));
      const [before] = await controls.charts(player);
      await controls.setText(player, source.replace("DEFAULT 35", "DEFAULT 85"));
      const [after] = await controls.charts(player);
      if (!before?.length || !after?.length ||
          (before.length === after.length && before.every((v, i) => v === after[i]))) {
        throw Error("The player preview did not change with the frame");
      }
      controls.close();
      return chart.length;
    }, {
      source: readFileSync(join(canvas, "hosted-player.av.sql"), "utf8"),
      transport: readFileSync(join(canvas, "modules/transport.av.sql"), "utf8"),
    });
    assert.ok(size > 0);
    assert.equal(await page.locator("iframe").count(), 0);
    console.log(engine, browser.version(), { size });
  } finally {
    await browser?.close();
    server.close();
  }
}

const limit = setTimeout(() => { console.error("Browser test timed out"); process.exit(1); }, 110000);
check().catch(error => { console.error(error); process.exitCode = 1; }).finally(() => clearTimeout(limit));
