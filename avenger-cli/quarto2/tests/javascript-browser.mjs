// Set ESBUILD_JS=1 to use the file example. ENGINE selects the browser.
import assert from "node:assert/strict";
import { cp, mkdtemp, rm } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { checkDocument, repo } from "./javascript-runtime.mjs";

const project = await mkdtemp(join(tmpdir(), "avenger-js-"));
const esbuild = process.env.ESBUILD_JS === "1";
const documentPath = join(project, esbuild ? "esbuild.av.qmd" : "shape.av.qmd");
try {
  await cp(join(repo,"examples/quarto-soccer"), project, {
    recursive: true, filter: path => !path.endsWith("node_modules") && !path.endsWith("_avenger"),
  });
  if (esbuild) {
    await rm(join(project, "avenger.lock"));
    await rm(join(project, "vendor"), { recursive: true });
  }
  await checkDocument(project, documentPath, { outputs: 3, tamper: !esbuild, playback });
} finally {
  await rm(project, {recursive: true, force: true});
}

async function playback(page, origin, engine) {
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
  assert.equal(await page.locator("iframe").count(),1);
  console.log(engine, "seek and play updated the pitch and history");
}
