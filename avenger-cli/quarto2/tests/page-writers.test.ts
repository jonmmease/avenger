import assert from "node:assert/strict";
import { test } from "node:test";

test("linked elements publish one accepted state across retries, warm-up and remount", async () => {
  let Chart, worker;
  // Exercise both sides of the worker protocol, including buffer transfers.
  const query = new URL("../../../avenger-query-web/runtime/", import.meta.url);
  let events = 0;
  Object.assign(globalThis, {
    window: { addEventListener() {} },
    self: {
      postMessage(data, transfer) { worker.onmessage({ data: structuredClone(data, { transfer }) }); },
    },
    Worker: class {
      constructor() { worker = this; }
      postMessage(data, transfer) { self.onmessage({ data: structuredClone(data, { transfer }) }); }
    },
    HTMLElement: class {
      style = {};
      classList = { toggle() {} };
      getAttribute(key) { return { graph: "data:application/octet-stream;base64,AA==", output: this.index }[key] ?? null; }
      hasAttribute(key) { return this.getAttribute(key) !== null; }
      querySelector() { return null; }
      dispatchEvent(e) { if (e.type !== "avenger-graph-error") events++; }
      append() {}
    },
    requestAnimationFrame(callback) { queueMicrotask(callback); },
    IntersectionObserver: class { unobserve() {} },
    customElements: { get() {}, define(_tag, element) { Chart = element; } },
    document: {
      baseURI: "https://example.org/",
      addEventListener() {},
      createElement() { return { style: {}, remove() {} }; },
    },
  });

  // The second render is superseded while it waits. The first chart changes
  // bytes on the retry, the second can only show the new state via setState.
  const glue = `
    export default function init() {}
    export class WorkerGraph {
      constructor() { WorkerGraph.instance = this; }
      writes = ["b"];
      readsEvents = false;
      hasInputStatements = false;
      ticksEachFrame = false;
      runs = 0;
      warm() { this.warmed = true; }
      async update(_frames, _at, input) { return input; }
      focus(id, bytes) { return !!bytes; }
      change(bytes, id) { this.origin = id; return true; }
      async run() {
        const n = ++this.runs;
        if (n === 2) return new Promise(resolve => { this.finish = () => resolve(null); });
        const charts = [Uint8Array.of(n), Uint8Array.of(7)];
        charts.state = Uint8Array.of(n);
        return charts;
      }
    }
    export const ChartView = {
      create(_canvas, bytes, options) {
        return {
          options, bytes, changes: [],
          setState(state, parts) { if (parts?.selections !== false) this.changes.push(state[0]); },
          setChart(next) { this.bytes = next; },
          state() { return Uint8Array.of(this.changes.at(-1)); },
          free() {}
        };
      }
    };`;
  const url = "data:text/javascript," + encodeURIComponent(glue);
  await import(new URL("avenger-query-worker.js", query));
  const { start } = await import("../../../avenger-chart-web/element/avenger-chart.js");
  await start({
    runtime: new URL("avenger-query.js", query),
    glue: url,
    wasm: "data:application/wasm;base64,AGFzbQEAAAA=",
  });
  async function mount(index, element = new Chart()) {
    element.index = index;
    element.isConnected = element.wanted = true;
    await element.create();
    return element;
  }
  const control = await mount(0);
  const sibling = await mount(1);
  const graph = (await import(url)).WorkerGraph.instance;
  const gesture = () => control.view.options.onChange({ selections: ["b"], variables: [], bytes: Uint8Array.of(99) });
  const flush = () => new Promise(resolve => setImmediate(resolve));
  gesture();
  gesture();
  assert.deepEqual(sibling.view.changes, [1]);
  await flush();
  graph.finish();
  await flush();
  assert.equal(graph.runs, 3);
  assert.equal(graph.origin, control.focusKey);
  assert.equal(control.view.bytes[0], 3);
  assert.deepEqual(sibling.view.changes, [1, 3]);
  sibling.view.options.onFocus({ selection: "b", bytes: Uint8Array.of(1) });
  await flush();
  assert.equal(graph.warmed, true);
  assert.equal(graph.runs, 3);
  sibling.disconnectedCallback();
  gesture();
  await flush();
  await mount(1, sibling);
  assert.equal(sibling.view.changes.at(-1), 4);
  assert.deepEqual((await mount(1)).view.changes, [4]);
  assert.equal(events, 4);
  assert.equal(graph.runs, 4);

  graph.change = () => false;
  control.view.changes.push(0);
  gesture();
  await flush();
  assert.equal(control.view.changes.at(-1), 4);
  assert.equal(graph.runs, 4);

  // A newer input arrives before the failing query settles.
  delete graph.change;
  graph.run = () => {
    delete graph.run;
    return Promise.reject(new Error("invalid bound"));
  };
  gesture();
  gesture();
  await flush();
  assert.equal(sibling.view.changes.at(-1), 5);
});
