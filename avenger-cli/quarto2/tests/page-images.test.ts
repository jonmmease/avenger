// Exercise the source element with a small stand-in for the generated library.
// The element can be tested independently of the checked-in WebAssembly bundle.
import assert from "node:assert/strict";
import { test } from "node:test";

test("the element passes the page's image base to each view unless overridden", async () => {
  let Chart;
  const views = [];
  Object.assign(globalThis, {
    HTMLElement: class {
      style = {};
      getAttribute(name) { return name === "image-base-url" ? this.base : null; }
      append() {}
    },
    requestAnimationFrame(callback) { queueMicrotask(callback); },
    IntersectionObserver: class {},
    customElements: { get() {}, define(_tag, element) { Chart = element; } },
    document: {
      baseURI: "https://example.org/reports/page.html",
      addEventListener() {},
      createElement() { return { style: {}, remove() {} }; },
    },
  });
  const glue = "export default function init() {} export const ChartView = { create(_canvas, _bytes, options) { return { options, free() {} }; } };";
  const { start } = await import("../../../avenger-chart-web/element/avenger-chart.js");
  await start({
    glue: "data:text/javascript," + encodeURIComponent(glue),
    wasm: "data:application/wasm;base64,AA==",
    imageBaseUrl: "../images/site/",
  });
  for (const base of [null, "other/photos", null]) {
    const element = new Chart();
    element.base = base;
    element.chartBytes = () => new Uint8Array([1]);
    element.isConnected = true;
    element.wanted = true;
    await element.create();
    views.push(element.view.options.imageBaseUrl);
  }
  assert.deepEqual(views, ["../images/site/", "other/photos", "../images/site/"]);
});
