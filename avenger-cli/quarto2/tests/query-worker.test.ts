// The actual element and worker with a deterministic clock, a held message
// queue and a tiny WorkerGraph stand-in. The browser suite uses the real Wasm.
import assert from "node:assert/strict";
import { test } from "node:test";
import { setImmediate as turn } from "node:timers/promises";

let generation = 0;
async function page(t, { framed = true, next = undefined } = {}) {
  t.mock.method(console, "warn", () => {});
  const version = ++generation;
  const posts = [], replies = [], calls = [], errors = [], listeners = {};
  const timers = new Map(), frames = new Map();
  let Chart, worker, time = 100, id = 0;
  const options = { framed, next, output: 1, fail: "", holdCreate: undefined, creates: 0 };
  class Graph {
    constructor(bytes) {
      if (!bytes[0]) throw Error("bad file");
    }
    get streamErrors() { return options.streamErrors ?? []; }
    get hasInputStatements() { return !!options.inputDriven; }
    async update(frames, at, changed) {
      if (frames.length) await this.push(frames);
      if (this.hasInputStatements && (changed || frames.length)) {
        calls.push(["advance", at]);
        return true;
      }
      if (at !== undefined) return this.tick(at);
      return frames.length !== 0;
    }
    get ticksEachFrame() { return options.framed; }
    get nextTick() { return options.next; }
    get readsEvents() { return true; }
    get hasTooltips() { return !!options.hasTooltips; }
    writes = options.writes ?? [];
    async warm() { calls.push(["warm"]); }
    async tooltip(chart, slot, params) {
      calls.push(["tooltip", chart, slot, params ? Array.from(params) : null]);
      if (options.holdTooltip) await options.holdTooltip;
      if (options.fail === "tooltip-wasm") {
        const error = Error("wasm trap");
        error.name = "AvengerWasmError";
        throw error;
      }
      if (options.fail === "tooltip") throw Error("bad tooltip");
      const value = options.tooltipOutput ?? 9;
      return value === null ? null : Uint8Array.of(value);
    }
    change(bytes) {
      if (options.fail === "change") throw Error("bad change");
      calls.push(["change", bytes[0]]);
      return true;
    }
    focus(key, bytes) { calls.push(["focus", key, bytes?.[0]]); return true; }
    async push(batch) {
      calls.push(["push", batch.length]);
      if (options.fail === "push") throw Error("bad push");
      return true;
    }
    async tick(at) {
      calls.push(["tick", at]);
      if (options.fail === "tick") throw Error("bad tick");
      return true;
    }
    async run() {
      calls.push(["run"]);
      if (options.retry) { options.retry = false; return undefined; }
      if (options.fail === "run") throw Error("bad run");
      const charts = [options.output === null ? null : Uint8Array.of(options.output)];
      if (options.state) charts.state = Uint8Array.of(options.state);
      return charts;
    }
    free() { calls.push(["free"]); }
  }
  class View {
    constructor(bytes, callbacks) {
      this.charts = [bytes[0]];
      this.callbacks = callbacks;
      this.tooltipReplies = [];
    }
    static async create(_, bytes, callbacks) {
      options.creates++;
      await options.holdCreate;
      if (options.fail === "create") throw Error("no GPU");
      return new View(bytes, callbacks);
    }
    setChart(bytes) {
      if (options.fail === "view") throw Error("invalid chart");
      this.charts.push(bytes[0]);
    }
    setState(bytes) { this.value = bytes[0]; }
    setTooltipReply(generation, slot, chart, error) {
      this.tooltipReplies.push({
        generation, slot, chart: chart ? Array.from(chart) : null, error,
      });
    }
    state() { return Uint8Array.of(0); }
    free() { calls.push(["freeView"]); }
  }
  class Element {
    style = {};
    isConnected = true;
    classList = { toggle() {} };
    getAttribute(key) { return key === "graph" ? this.url : null; }
    hasAttribute(key) { return this.getAttribute(key) !== null; }
    querySelector(key) { if (key.startsWith("script")) return this.script; }
    append(child) { if (child.type) this.script = child; }
    closest() { return null; }
    dispatchEvent(event) {
      if (event.type === "avenger-graph-error") errors.push(event.detail.phase);
    }
  }
  const mocks = {
    Graph, View,
    window: { addEventListener(key, fn) { listeners[key] = fn; } },
    self: { postMessage(msg, transfer) { replies.push(structuredClone(msg, { transfer })); } },
    Worker: class {
      constructor(url) {
        assert.match(url.href, /avenger-query-worker\.js\?v=/);
        assert.equal(worker, undefined);
        worker = this;
      }
      postMessage(data, transfer) { posts.push(structuredClone(data, { transfer })); }
      terminate() { this.stopped = true; }
    },
    performance: { now: () => time },
    requestAnimationFrame(fn) { frames.set(++id, fn); return id; },
    cancelAnimationFrame(key) { frames.delete(key); },
    setTimeout(fn, ms) { timers.set(++id, { fn, ms }); return id; },
    clearTimeout(key) { timers.delete(key); },
    HTMLElement: Element,
    customElements: { get() {}, define(_, type) { Chart = type; } },
    IntersectionObserver: class { unobserve() {} },
    document: {
      baseURI: "https://example.com/report/", addEventListener() {},
      createElement() { return { style: {}, remove() {} }; },
    },
    fetch: async url => new Response(url === "module"
      ? Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0)
      : Uint8Array.of(url.endsWith("bad") ? 0 : 1)),
  };
  for (const [key, value] of Object.entries(mocks)) {
    const original = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => original ? Object.defineProperty(globalThis, key, original) : delete globalThis[key]);
  }
  const path = "../../../avenger-chart-web/element/";
  const query = new URL("../../../avenger-query-web/runtime/", import.meta.url);
  await import(new URL("avenger-query-worker.js?v=" + version, query));
  const { start } = await import(path + "avenger-chart.js?v=" + version);
  const glue = "export default function init(){} export const WorkerGraph=globalThis.Graph, ChartView=globalThis.View;";
  const runtime = new URL("avenger-query.js?v=" + version, query);
  const config = { wasm: "module", glue: "data:text/javascript," + encodeURIComponent(glue) + "#" + version, fonts: [] };
  await start({ ...config, runtime });
  const mount = (url = "a") => {
    const el = new Chart();
    el.url = url;
    el.approach();
    return el;
  };
  async function finish(kind = "step") {
    await turn();
    const data = posts.shift();
    assert.equal(data?.kind, kind);
    mocks.self.onmessage({ data });
    await turn();
    assert.equal(replies.length, 1);
    worker.onmessage({ data: replies.shift() });
    await turn();
    return data;
  }
  function animation() {
    const pending = [...frames.values()];
    frames.clear();
    pending.forEach(fn => fn());
  }
  function wake() {
    const [key, task] = timers.entries().next().value;
    timers.delete(key);
    task.fn();
  }
  return {
    mount, finish, animation, wake, timers, options, calls, errors, posts, listeners,
    async runtime(options) {
      const { createRuntime } = await import(runtime);
      return createRuntime({ ...config, ...options });
    },
    stopped: () => worker.stopped,
    failWorker: () => worker.onerror(),
    frame() { animation(); wake(); },
    advance(ms) { time += ms; },
  };
}

function change(el, value) {
  const bytes = Uint8Array.of(value);
  el.view.callbacks.onChange({ selections: ["brush"], variables: [], bytes });
  return bytes;
}

test("a slow frame keeps one tick, ordered events and immediate replies", async t => {
  const p = await page(t);
  const el = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.frame();
  for (let i = 0; i < 85; i++) el.view.callbacks.onEvents(Uint8Array.of(i));
  for (let i = 0; i < 4; i++) p.frame();
  const input = change(el, 7);
  input[0] = 9;
  p.advance(40);
  p.animation(); // Reply races the latest after-frame task.
  const stale = [...p.timers.values()][0].fn;
  assert.equal(p.posts.length, 1);
  p.options.output = 2;
  await p.finish();
  assert.deepEqual(el.view.charts, [1, 2]);
  assert.equal(p.timers.size, 0);
  stale();
  assert.equal(p.posts[0].at, 140);
  assert.deepEqual(p.posts[0].frames.map(b => b[0]), Array.from({ length: 85 }, (_, i) => i));
  p.options.output = 3;
  await p.finish();
  assert.deepEqual(p.calls.slice(-4), [["change", 7], ["push", 85], ["tick", 140], ["run"]]);
  assert.deepEqual(el.view.charts, [1, 2, 3]);
  assert.equal(el.script, undefined);
  assert.equal(p.posts.length, 0);
});

test("a waiting peer runs first and an early periodic wake arms again", async t => {
  const p = await page(t, { framed: false, next: 120 });
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.wake();
  assert.equal([...p.timers.values()][0].ms, 20);
  change(a, 1);
  change(a, 2);
  const b = p.mount("b");
  p.advance(21);
  p.wake();
  await p.finish();
  await p.finish("open");
  assert.ok(b.view);
  assert.equal(p.posts[0].at, 121);
  p.options.framed = true;
  p.options.next = undefined;
  await p.finish();
  assert.equal(p.posts.length, 0);
  p.frame();
  assert.equal(p.posts.length, 1);
});

test("a framed focus pass leaves events for the tick and errors release the worker", async t => {
  const p = await page(t);
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  a.view.callbacks.onEvents(Uint8Array.of(1));
  a.view.callbacks.onFocus({ selection: "brush", bytes: Uint8Array.of(2) });
  const focus = await p.finish();
  assert.equal(focus.at, undefined);
  assert.deepEqual(focus.frames, []);
  assert.deepEqual(p.calls.at(-1), ["warm"]);
  p.frame();
  p.options.output = 2;
  p.options.fail = "tick";
  await p.finish();
  // A rejected delivery cannot publish a partial model.
  assert.deepEqual(a.view.charts, [1]);
  p.options.fail = "run";
  change(a, 3);
  await p.finish();
  p.options.fail = "";
  p.options.output = 4;
  change(a, 4);
  await p.finish();
  assert.deepEqual(a.view.charts, [1, 4]);
  assert.deepEqual(p.errors, ["push", "run"]);
});

test("a late create catches up, and a disconnected session opens only once", async t => {
  const p = await page(t);
  const a = p.mount();
  await p.finish("init");
  a.disconnectedCallback();
  await p.finish("open");
  assert.equal(p.timers.size, 0);
  let release;
  p.options.holdCreate = new Promise(resolve => { release = resolve; });
  a.approach();
  await turn();
  p.frame();
  p.options.output = 2;
  await p.finish();
  release();
  await turn();
  assert.deepEqual(a.view.charts, [1, 2]);
  p.frame();
  a.setChart(Uint8Array.of(8));
  p.options.output = 3;
  await p.finish();
  assert.deepEqual(a.view.charts, [1, 2, 8]);
});

test("open failures stay local and a dead worker rejects every pending group", async t => {
  const p = await page(t);
  p.mount("bad");
  const b = p.mount("b");
  await p.finish("init");
  await p.finish("open");
  await p.finish("open");
  assert.ok(b.view);
  const c = p.mount("c");
  const d = p.mount("d");
  await turn();
  p.failWorker();
  await Promise.all([c.creating, d.creating]);
  assert.deepEqual(p.errors, ["open", "worker", "worker", "worker"]);
  assert.equal(p.timers.size, 0);
});

test("a mode change releases queued events and cancels a stale tick", async t => {
  const p = await page(t);
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.frame();
  a.view.callbacks.onEvents(Uint8Array.of(8));
  p.frame();
  p.options.framed = false;
  p.options.next = 101;
  await p.finish();
  p.options.fail = "push";
  const pending = await p.finish();
  assert.equal(pending.at, undefined);
  assert.equal(pending.frames.length, 1);
  assert.deepEqual(p.errors, ["push"]);
  assert.equal([...p.timers.values()][0].ms, 16);
  const timer = [...p.timers.values()][0].fn;
  p.listeners.pagehide({ persisted: true });
  p.advance(20);
  timer();
  assert.equal(p.posts.length, 0);
  p.listeners.pageshow({ persisted: true });
  p.wake();
  assert.equal((await p.finish()).at, 120);
  a.view.callbacks.onFocus({ selection: "brush", bytes: Uint8Array.of(2) });
  await p.finish();
  p.advance(20); // Disconnect after the deadline but before the timer fires.
  a.disconnectedCallback();
  const clear = await p.finish();
  assert.equal(clear.inputs[0].bytes, undefined);
  assert.equal(clear.at, undefined);
  assert.equal(p.timers.size, 0);
  p.listeners.pagehide({ persisted: false });
  assert.equal(p.timers.size, 0);
  assert.deepEqual(p.errors, ["push"]);
});

test("a null slot waits for fresh bytes, and a bad view cannot block its peer", async t => {
  const p = await page(t);
  const first = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.options.output = null;
  p.frame();
  await p.finish();
  assert.deepEqual(first.view.charts, [1]);
  const second = p.mount();
  await turn();
  assert.ok(!second.view);
  first.view.setChart = () => { throw Error("bad view"); };
  p.options.output = 2;
  p.frame();
  await p.finish();
  assert.deepEqual(second.view.charts, [2]);
  assert.deepEqual(p.errors, ["view"]);
  p.frame();
  await p.finish();
  assert.deepEqual(p.errors, ["view"]); // unchanged bytes are omitted
});

test("an invalid change closes one graph and a fresh session can still run", async t => {
  const p = await page(t);
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.options.fail = "change";
  change(a, 1);
  await p.finish();
  assert.deepEqual(p.errors, ["change"]);
  assert.equal(p.calls.filter(([op]) => op === "free").length, 1);
  const b = p.mount("b");
  await p.finish("open");
  assert.ok(b.view);
  b.view.callbacks.onEvents(Uint8Array.of(9));
  p.animation();
  b.disconnectedCallback();
  assert.equal(p.timers.size, 0);
  assert.equal(p.posts.length, 0);
});

test("a host chart draws immediately while graph opening is stalled", async t => {
  const p = await page(t);
  const el = p.mount();
  await p.finish("init");
  el.setChart(Uint8Array.of(9));
  await turn();
  assert.deepEqual(el.view.charts, [9]);
  el.view.callbacks.onEvents(Uint8Array.of(4));
  await p.finish("open");
  assert.deepEqual(el.view.charts, [9]);
  p.frame();
  p.options.output = 2;
  await p.finish();
  assert.deepEqual(el.view.charts, [9, 2]);
  assert.ok(p.calls.some(([op]) => op === "push"));
  el.disconnectedCallback();
  el.approach();
  p.animation();
  await turn();
  assert.deepEqual(el.view.charts, [2]);
  p.frame();
  assert.equal(p.posts.length, 1);
});

test("a frame waiting for a tick cannot supersede a host chart early", async t => {
  const p = await page(t);
  const el = p.mount();
  await p.finish("init");
  await p.finish("open");
  change(el, 1);
  change(el, 2);
  el.setChart(Uint8Array.of(9));
  el.view.callbacks.onEvents(Uint8Array.of(3));
  p.options.output = 2;
  await p.finish();
  p.options.output = 3;
  await p.finish();
  assert.deepEqual(el.view.charts, [1, 9]);
  p.frame();
  p.options.output = 4;
  await p.finish();
  assert.deepEqual(el.view.charts, [1, 9, 4]);
});

test("a host override supersedes queued input until a later change, even off screen", async t => {
  const p = await page(t, { framed: false });
  const el = p.mount();
  await p.finish("init");
  await p.finish("open");
  change(el, 1);
  change(el, 2);
  el.setChart(Uint8Array.of(9));
  p.options.output = 2;
  await p.finish();
  p.options.output = 3;
  await p.finish();
  assert.deepEqual(el.view.charts, [1, 9]);
  change(el, 3);
  el.leave();
  p.options.output = 4;
  await p.finish();
  el.approach();
  // Finish the two animation callbacks of the previous mount.
  p.animation();
  await turn();
  p.animation();
  await turn();
  assert.deepEqual(el.view.charts, [4]);
});

test("only one canvas starts while the host replaces an inline chart", async t => {
  const p = await page(t);
  let release;
  p.options.holdCreate = new Promise(resolve => { release = resolve; });
  const el = p.mount(null);
  await turn();
  el.setChart(Uint8Array.of(1));
  await turn();
  el.setChart(Uint8Array.of(2));
  await turn();
  assert.equal(p.options.creates, 1);
  release();
  await turn();
  assert.deepEqual(el.view.charts, [2]);
});

test("a rejected replacement preserves pending state and a failed create waits for remount", async t => {
  const p = await page(t);
  let release;
  p.options.holdCreate = new Promise(resolve => { release = resolve; });
  const el = p.mount();
  await p.finish("init");
  await p.finish("open");
  el.setState(Uint8Array.of(5));
  p.frame();
  p.options.output = 2;
  await p.finish();
  p.options.fail = "view";
  release();
  await turn();
  assert.equal(el.view.value, 5);
  assert.deepEqual(p.errors, ["view"]);
  p.options.output = 3;
  p.options.state = 6;
  p.frame();
  await p.finish();
  assert.equal(el.view.value, 6);
  p.options.fail = "create";
  const peer = p.mount();
  await turn();
  assert.ok(!peer.view);
  p.frame();
  p.options.output = 3;
  await p.finish();
  assert.equal(p.options.creates, 2);
});

test("overload closes the stalled session after its active pass", async t => {
  const p = await page(t);
  const el = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.frame();
  const bytes = new Uint8Array(1);
  for (let i = 0; i <= 65536; i++) el.view.callbacks.onEvents(bytes);
  assert.deepEqual(p.errors, ["overflow"]);
  await p.finish();
  await p.finish("close");
  assert.equal(p.calls.filter(([op]) => op === "free").length, 1);
  assert.equal(p.posts.length, 0);
});

test("standalone graphs own their inputs, linked views and update subscriptions", async t => {
  const p = await page(t, { framed: false });
  const runtime = await p.runtime();
  const bytes = Uint8Array.of(1);
  const opening = runtime.openGraph(bytes.buffer);
  await p.finish("init");
  await p.finish("open");
  const graph = await opening;
  const updates = [];
  const unsubscribe = graph.onUpdate(({ output, bytes }) => {
    updates.push([output, bytes?.[0]]);
    if (bytes) bytes[0] = 99;
  });
  const a = await graph.createView({});
  let release;
  p.options.holdCreate = new Promise(resolve => { release = resolve; });
  const creating = graph.createView({});
  change(a, 5);
  p.options.output = 2;
  await p.finish();
  release();
  const b = await creating;
  assert.deepEqual(b.view.charts, [1, 2]);
  assert.equal(b.view.value, 5);
  assert.deepEqual(updates, [[0, 1], [0, 2]]);
  unsubscribe();
  a.close();
  graph.focus(1, bytes);
  assert.throws(() => graph.push(undefined), TypeError);
  graph.push(bytes.buffer);
  graph.change(bytes);
  p.options.output = 3;
  await p.finish();
  await p.finish();
  assert.deepEqual([...bytes], [1]);
  assert.deepEqual(a.view.charts, [1, 2]);
  assert.deepEqual(b.view.charts, [1, 2, 3]);
  assert.equal(updates.length, 2);
  graph.close();
  await p.finish("close");
  assert.equal(p.calls.filter(([op]) => op === "freeView").length, 2);
  assert.throws(() => graph.change(bytes), /closed/);
  runtime.close();
  assert.ok(p.stopped());
});

test("standalone views wait for SQL state even when chart bytes stay the same", async t => {
  const p = await page(t, { framed: false });
  p.options.writes = ["brush"];
  p.options.state = 1;
  const runtime = await p.runtime();
  const opening = runtime.openGraph(Uint8Array.of(1));
  await p.finish("init");
  await p.finish("open");
  const graph = await opening;
  const states = [];
  graph.onUpdate(({ state }) => states.push(state[0]));
  const source = await graph.createView({});
  const peer = await graph.createView({});
  change(source, 99);
  assert.equal(peer.view.value, 1);
  p.options.state = 2;
  await p.finish();
  assert.equal(peer.view.value, 2);
  assert.deepEqual(peer.view.charts, [1]);
  assert.deepEqual(states, [1, 2]);
  source.view.callbacks.onFocus({ selection: "brush", bytes: Uint8Array.of(1) });
  await p.finish();
  source.view.callbacks.onFocus({ selection: null, bytes: Uint8Array.of(0) });
  source.close();
  await p.finish();
  assert.deepEqual(p.calls.filter(([op]) => op === "focus").map(([, , value]) => value), [1, 0]);
  assert.equal(p.posts.length, 0);
  runtime.close();
});

test("closing a runtime releases pending views and rejects pending opens", async t => {
  const p = await page(t);
  const runtime = await p.runtime();
  const opening = runtime.openGraph("a");
  await p.finish("init");
  await p.finish("open");
  const graph = await opening;
  let release;
  p.options.holdCreate = new Promise(resolve => { release = resolve; });
  const creating = graph.createView({});
  const pending = runtime.openGraph(Uint8Array.of(1));
  runtime.close();
  release();
  await assert.rejects(pending, /teardown/);
  await assert.rejects(creating, /closed/);
  await assert.rejects(runtime.openGraph("a"), /closed/);
  assert.equal(p.calls.filter(([op]) => op === "freeView").length, 1);
  assert.ok(p.stopped());
});

test("standalone open rejects once and later failures identify the affected graph", async t => {
  const p = await page(t, { framed: false });
  const errors = [];
  const runtime = await p.runtime({ onError: error => errors.push(error) });
  await assert.rejects(runtime.openGraph({}), TypeError);
  assert.equal(p.posts.length, 0);
  const failed = assert.rejects(runtime.openGraph("bad"), /open failed/);
  await p.finish("init");
  await p.finish("open");
  await failed;
  assert.deepEqual(errors, []);
  const opening = runtime.openGraph(Uint8Array.of(0, 1).subarray(1));
  await p.finish("open");
  const graph = await opening;
  p.options.fail = "run";
  graph.change(Uint8Array.of(1));
  await p.finish();
  assert.equal(errors[0].graph, graph);
  assert.equal(errors[0].phase, "run");
  assert.ok(errors[0].recoverable);
  runtime.close();
});

test("input-driven graphs process a complete gesture once and stay idle", async t => {
  const p = await page(t, { framed: false });
  p.options.inputDriven = true;
  const a = p.mount(), b = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.calls.length = 0;
  a.view.callbacks.onEvents(Uint8Array.of(8));
  change(a, 3);
  await turn();
  change(a, 4);
  a.view.callbacks.onEvents(Uint8Array.of(9));
  p.options.output = 2;
  await p.finish();
  p.options.output = 3;
  await p.finish();
  assert.deepEqual(p.calls, [
    ["change",3], ["push",1], ["advance",undefined], ["run"],
    ["change",4], ["push",1], ["advance",undefined], ["run"],
  ]);
  assert.deepEqual(a.view.charts, [1, 2, 3]);
  assert.deepEqual(b.view.charts, [1, 2, 3]);
  change(b,5);
  await p.finish();
  assert.deepEqual(p.calls.slice(-3), [["change",5],["advance",undefined],["run"]]);
  p.animation();
  await turn();
  assert.equal(p.timers.size,0);
  assert.equal(p.posts.length,0);
});

test("a graph with both frame and input statements advances once per frame", async t => {
  const p = await page(t);
  p.options.inputDriven = true;
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.calls.length = 0;
  change(a,3);
  a.view.callbacks.onEvents(Uint8Array.of(8));
  await turn();
  assert.equal(p.posts.length,0);
  p.frame();
  await p.finish();
  assert.deepEqual(p.calls,[["change",3],["push",1],["advance",100],["run"]]);
});

test("a periodic tick does not replay input that the graph already processed", async t => {
  const p = await page(t, { framed: false, next: 120 });
  p.options.inputDriven = true;
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.calls.length = 0;
  a.view.callbacks.onEvents(Uint8Array.of(8));
  await p.finish();
  p.advance(20);
  p.wake();
  await p.finish();
  assert.deepEqual(p.calls, [
    ["push", 1], ["advance", undefined], ["run"],
    ["tick", 120], ["run"],
  ]);
});

test("disconnecting the last view delivers the pending batch without a frame tick", async t => {
  const p = await page(t);
  p.options.inputDriven = true;
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.calls.length = 0;
  a.view.callbacks.onEvents(Uint8Array.of(7));
  change(a, 2);
  await turn();
  assert.equal(p.posts.length, 0);
  a.disconnectedCallback();
  await p.finish();
  assert.deepEqual(p.calls, [["freeView"], ["change", 2], ["push", 1], ["advance", undefined], ["run"]]);
  p.animation();
  assert.equal(p.timers.size, 0);
});

for (const inputDriven of [false, true]) {
  test(`a publication retry preserves queued events and inputs (inputDriven=${inputDriven})`, async t => {
    const p = await page(t, { framed: false });
    p.options.inputDriven = inputDriven;
    const a = p.mount();
    await p.finish("init");
    await p.finish("open");
    p.calls.length = 0;
    p.options.retry = true;
    change(a, 1);
    await turn();
    change(a, 2);
    a.view.callbacks.onEvents(Uint8Array.of(7));
    await p.finish();
    await p.finish();
    await p.finish();
    const advance = inputDriven ? [["advance", undefined]] : [];
    assert.deepEqual(p.calls, [
      ["change", 1], ...advance, ["run"],
      ["run"],
      ["change", 2], ["push", 1], ...advance, ["run"],
    ]);
  });
}

test("a stream fault reports once while healthy charts keep changing", async t => {
  const p = await page(t);
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.options.streamErrors = ["gesture failed"];
  for (const value of [2, 3]) {
    p.options.output = value;
    a.view.callbacks.onEvents(Uint8Array.of(value));
    p.frame();
    await p.finish();
  }
  assert.deepEqual(p.errors, ["stream"]);
  assert.deepEqual(a.view.charts, [1, 2, 3]);
});

test("a rejected frame reports a stream fault from the accepted prefix once", async t => {
  const p = await page(t);
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.options.streamErrors = ["gesture failed"];
  for (const failure of ["push", ""]) {
    p.options.fail = failure;
    a.view.callbacks.onEvents(Uint8Array.of(7));
    p.frame();
    await p.finish();
    assert.deepEqual(p.errors, ["stream", "push"]);
  }
});

test("a fault during startup is reported once even without later input", async t => {
  const p = await page(t);
  const a = p.mount();
  p.options.streamErrors = ["timer failed"];
  await p.finish("init");
  await p.finish("open");
  assert.deepEqual(p.errors, ["stream"]);
  a.view.callbacks.onEvents(Uint8Array.of(5));
  p.frame();
  await p.finish();
  assert.deepEqual(p.errors, ["stream"]);
});

test("tooltip round-trip does not call setChart or mutate base chart state", async t => {
  const p = await page(t, { framed: false });
  p.options.hasTooltips = true;
  p.options.tooltipOutput = 42;
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.calls.length = 0;
  const params = Uint8Array.of(10, 20);
  a.view.callbacks.onTooltipRequest({ generation: 1, slot: 0, params });
  params[0] = 99;
  const sent = await p.finish("tooltip");
  assert.equal(sent.chart, 0);
  assert.equal(sent.slot, 0);
  assert.deepEqual(Array.from(sent.params), [10, 20]);
  assert.deepEqual(p.calls, [["tooltip", 0, 0, [10, 20]]]);
  assert.deepEqual(a.view.charts, [1]);
  assert.deepEqual(a.view.tooltipReplies, [
    { generation: 1, slot: 0, chart: [42], error: undefined },
  ]);
});

test("tooltip requests coalesce latest-wins per view, discard stale replies, and cancel on null", async t => {
  const p = await page(t, { framed: false });
  p.options.hasTooltips = true;
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.calls.length = 0;
  // First request goes in flight immediately.
  a.view.callbacks.onTooltipRequest({ generation: 1, slot: 0, params: Uint8Array.of(1) });
  await turn();
  // While gen 1 is in flight, gen 2 then gen 3 replace it (only gen 3 should run).
  a.view.callbacks.onTooltipRequest({ generation: 2, slot: 0, params: Uint8Array.of(2) });
  a.view.callbacks.onTooltipRequest({ generation: 3, slot: 0, params: Uint8Array.of(3) });
  p.options.tooltipOutput = 11;
  await p.finish("tooltip");
  // Gen 1 reply must be discarded because gen 3 is latest.
  assert.deepEqual(a.view.tooltipReplies, []);
  p.options.tooltipOutput = 33;
  await p.finish("tooltip");
  assert.deepEqual(a.view.tooltipReplies, [
    { generation: 3, slot: 0, chart: [33], error: undefined },
  ]);
  assert.deepEqual(p.calls, [
    ["tooltip", 0, 0, [1]],
    ["tooltip", 0, 0, [3]],
  ]);
  // Sending null cancels pending tooltip requests.
  a.view.callbacks.onTooltipRequest({ generation: 4, slot: 0, params: Uint8Array.of(4) });
  await turn();
  a.view.callbacks.onTooltipRequest({ generation: 5, slot: 0, params: Uint8Array.of(5) });
  a.view.callbacks.onTooltipRequest(null);
  await p.finish("tooltip");
  assert.equal(p.posts.length, 0);
  assert.equal(a.view.tooltipReplies.length, 1);
});

test("queued step dispatches before queued tooltip", async t => {
  const p = await page(t, { framed: false });
  p.options.hasTooltips = true;
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.calls.length = 0;
  // Hold the worker busy with tooltip gen 1.
  a.view.callbacks.onTooltipRequest({ generation: 1, slot: 0, params: Uint8Array.of(1) });
  await turn();
  // Queue tooltip gen 2 first, then a change (step).
  a.view.callbacks.onTooltipRequest({ generation: 2, slot: 0, params: Uint8Array.of(2) });
  change(a, 7);
  await p.finish("tooltip");
  // Step must dispatch before tooltip gen 2.
  assert.equal(p.posts[0].kind, "step");
  await p.finish("step");
  assert.equal(p.posts[0].kind, "tooltip");
  p.options.tooltipOutput = 22;
  await p.finish("tooltip");
  assert.deepEqual(a.view.tooltipReplies, [
    { generation: 2, slot: 0, chart: [22], error: undefined },
  ]);
});

test("recoverable tooltip error keeps the graph session alive", async t => {
  const p = await page(t, { framed: false });
  p.options.hasTooltips = true;
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.calls.length = 0;
  p.options.fail = "tooltip";
  a.view.callbacks.onTooltipRequest({ generation: 1, slot: 0, params: Uint8Array.of(1) });
  await p.finish("tooltip");
  assert.deepEqual(a.view.tooltipReplies, [
    { generation: 1, slot: 0, chart: null, error: "tooltip query failed" },
  ]);
  assert.ok(!p.calls.some(([name]) => name === "free"));
  assert.deepEqual(p.errors, []);
  // Subsequent step and tooltip still succeed.
  p.options.fail = "";
  p.options.output = 5;
  change(a, 3);
  await p.finish("step");
  assert.deepEqual(a.view.charts, [1, 5]);
  p.options.tooltipOutput = 55;
  a.view.callbacks.onTooltipRequest({ generation: 2, slot: 0, params: Uint8Array.of(2) });
  await p.finish("tooltip");
  assert.deepEqual(a.view.tooltipReplies[1], {
    generation: 2, slot: 0, chart: [55], error: undefined,
  });
});

test("AvengerWasmError in tooltip closes the session and reports wasm", async t => {
  const p = await page(t, { framed: false });
  p.options.hasTooltips = true;
  const a = p.mount();
  await p.finish("init");
  await p.finish("open");
  p.calls.length = 0;
  p.options.fail = "tooltip-wasm";
  a.view.callbacks.onTooltipRequest({ generation: 1, slot: 0, params: Uint8Array.of(1) });
  await p.finish("tooltip");
  assert.ok(p.calls.some(([name]) => name === "free"));
  assert.deepEqual(p.errors, ["wasm"]);
});

test("static host chart draws before open finishes and sends queued tooltip right after open", async t => {
  const p = await page(t, { framed: false });
  p.options.hasTooltips = true;
  p.options.tooltipOutput = 77;
  const a = p.mount();
  await p.finish("init");
  a.setChart(Uint8Array.of(9));
  await turn();
  // View is already created from the inline host chart while open is still pending.
  assert.deepEqual(a.view.charts, [9]);
  a.view.callbacks.onTooltipRequest({ generation: 1, slot: 0, params: Uint8Array.of(8) });
  await p.finish("open");
  await p.finish("tooltip");
  assert.deepEqual(a.view.tooltipReplies, [
    { generation: 1, slot: 0, chart: [77], error: undefined },
  ]);
});
