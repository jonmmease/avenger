// Exercise the source element with a small stand-in for the generated library.
// The element can be tested independently of the checked-in WebAssembly bundle.
import assert from "node:assert/strict";
import { test } from "node:test";

test("linked inline charts share selections and can override the page's image base", async () => {
  let Chart;
  const views = [];
  Object.assign(globalThis, {
    HTMLElement: class {
      style = {};
      getAttribute(name) { return name === "group" ? "linked" : name === "image-base-url" ? this.base : null; }
      hasAttribute(name) { return this.getAttribute(name) != null; }
      querySelector() { return { textContent: "AQ==" }; }
      dispatchEvent() {}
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
  const glue = "export default function init() {} export const ChartView = { create(_canvas, _bytes, options) { return { options, setState(bytes) { this.value = bytes[0]; }, free() {} }; } };";
  const { start } = await import("../../../avenger-chart-web/element/avenger-chart.js");
  await start({
    glue: "data:text/javascript," + encodeURIComponent(glue),
    wasm: "data:application/wasm;base64,AA==",
    imageBaseUrl: "../images/site/",
  });
  for (const base of [null, "other/photos", null]) {
    const element = new Chart();
    element.base = base;
    element.isConnected = true;
    element.wanted = true;
    await element.create();
    views.push(element.view);
  }
  assert.deepEqual(views.map(v => v.options.imageBaseUrl), ["../images/site/", "other/photos", "../images/site/"]);
  views[0].options.onChange({ selections: ["brush"], variables: [], bytes: Uint8Array.of(7) });
  assert.deepEqual(views.map(v => v.value), [undefined, 7, 7]);
});
