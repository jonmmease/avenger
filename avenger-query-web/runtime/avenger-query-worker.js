// One module worker per runtime. A request owns the graph across every await.
// Publish chart bytes and SQL selection state together after a successful run.
const version = 2;
const sessions = new Map();
let library;

// Only the host supplies module URLs. The graph carries definition IDs.
function factory(module) {
  return () => {
    const e = new WebAssembly.Instance(module, {}).exports;
    e._initialize?.();
    // Each operation gets a fresh view because a guest can grow its memory.
    return (operation, address, data) => {
      switch (operation) {
        case "size": return e.memory.buffer.byteLength;
        case "alloc": return e.av_alloc(address) >>> 0;
        case "write": return new Uint8Array(e.memory.buffer, address, data.length).set(data);
        case "call": return e.av_call(address) >>> 0;
        case "read": return new Uint8Array(e.memory.buffer, address, data);
        case "release": return e.av_release();
        default: throw Error("unknown guest operation");
      }
    };
  };
}

async function fetchModule(url, signal, remaining) {
  if (remaining <= 0) throw Error("Wasm publication exceeds limit");
  const response = await fetch(url, { signal, mode: "same-origin", redirect: "error" });
  if (!response.ok || !response.body) throw Error("missing Wasm module");
  let body = response.body;
  const raw = new URL(url).pathname.endsWith(".gz") &&
    !response.headers.get("Content-Encoding")?.split(",").some(token => /^(x-)?gzip$/i.test(token.trim()));
  if (raw) {
    let transport = 9 << 20;
    body = body.pipeThrough(new TransformStream({
      transform(chunk, controller) {
        transport -= chunk.byteLength;
        if (transport < 0) throw Error("oversized compressed Wasm module");
        controller.enqueue(chunk);
      }
    })).pipeThrough(new DecompressionStream("gzip"));
  }
  const limit = Math.min(8 << 20, remaining);
  const reader = body.getReader();
  let bytes = new Uint8Array(0);
  let size = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return size === bytes.length ? bytes : bytes.slice(0, size);
      const end = size + value.byteLength;
      if (end > limit) throw Error("oversized Wasm module");
      if (end > bytes.length) {
        const next = new Uint8Array(Math.min(limit, Math.max(4096, end, 2 * bytes.length)));
        next.set(bytes);
        bytes = next;
      }
      bytes.set(value, size);
      size = end;
    }
  } finally {
    reader.cancel().catch(() => {});
  }
}

const compiled = new Map();
async function loadWasm(entries) {
  const definitions = Object.create(null);
  const binaries = new Map();
  const factories = new Map();
  const loaded = new Map();
  const abort = new AbortController();
  const timer = setTimeout(() => abort.abort(), 20000);
  let remaining = 64 << 20;
  try {
    for (const { id, url, definition } of entries) {
      abort.signal.throwIfAborted();
      const key = JSON.stringify(definition.digest);
      const bytes = loaded.get(key) ?? await fetchModule(url, abort.signal, remaining);
      library.WorkerGraph.checkWasm(id, JSON.stringify(definition), bytes);
      if (!loaded.has(key)) {
        remaining -= bytes.byteLength;
        loaded.set(key, bytes);
      }
      let code = compiled.get(key);
      if (!code) code = { module: await WebAssembly.compile(bytes), size: bytes.byteLength };
      abort.signal.throwIfAborted();
      compiled.delete(key);
      compiled.set(key, code);
      while (compiled.size > 16 || [...compiled.values()].reduce((n, e) => n + e.size, 0) > 64 << 20) {
        compiled.delete(compiled.keys().next().value);
      }
      definitions[id] = definition;
      binaries.set(id, bytes);
      factories.set(id, factory(code.module));
    }
    return [JSON.stringify(definitions), binaries, factories];
  } finally {
    clearTimeout(timer);
    abort.abort();
  }
}

async function openGraph({ bytes, javascript, wasm }) {
  if (!javascript && !wasm) return new library.WorkerGraph(bytes);
  {
    const required = JSON.parse(library.WorkerGraph.functionIds(bytes));
    for (const [ids, entries] of [[required.wasm, wasm ?? []], [required.javascript, javascript?.entries ?? []]]) {
      const actual = entries.map(e => e.id).sort();
      if (actual.length !== ids.length || actual.some((id, i) => id !== ids[i])) {
        throw Error("wrong graph bindings");
      }
    }
  }
  const bindings = wasm ? await loadWasm(wasm) : ["{}", new Map(), new Map()];
  const functions = new Map();
  const definitions = Object.create(null);
  if (javascript) {
    const { bridge, entries } = javascript;
    const [{ default: bind }, modules] = await Promise.all([
      import(bridge), Promise.all(entries.map(entry => import(entry.url))),
    ]);
    for (const [i, { id, signature, definition }] of entries.entries()) {
      const invoke = bind(signature);
      functions.set(id, input => invoke(modules[i], input));
      definitions[id] = definition;
    }
  }
  return library.WorkerGraph.openPublished(bytes, JSON.stringify(definitions), functions, ...bindings);
}

let dead = false;
let tail = Promise.resolve();

self.onmessage = ({ data }) => {
  tail = tail.then(() => respond(data)).catch(() => self.postMessage({ fatal: "worker" }));
};
self.onmessageerror = () => self.postMessage({ fatal: "message" });

function close(id) {
  const session = sessions.get(id);
  sessions.delete(id);
  session?.graph.free();
}

async function respond(request) {
  if (dead) return;
  const { kind, id, sequence } = request;
  const reply = { version, kind, id, sequence, warnings: [] };
  try {
    if (request.version !== version) throw Error("protocol mismatch");
    if (kind === "init") {
      library = await import(request.glue);
      await library.default({ module_or_path: request.module });
    } else if (kind === "open") {
      const graph = await openGraph(request);
      const session = { graph, charts: [], revision: 0, dirty: false };
      sessions.set(id, session);
      reply.readsEvents = graph.readsEvents;
      reply.inputDriven = graph.hasInputStatements;
      reply.writes = graph.writes;
      publish(session, await graph.run(), reply);
    } else if (kind === "step") {
      await step(sessions.get(id), request, reply);
    } else if (kind === "close") {
      close(id);
    } else {
      throw Error("invalid operation");
    }
    const session = sessions.get(id);
    if (session) {
      reply.framed = session.graph.ticksEachFrame;
      reply.next = session.graph.nextTick;
      reply.revision = session.revision;
    }
    const transfers = (reply.outputs ?? []).flatMap(([, bytes]) => bytes ? [bytes.buffer] : []);
    if (reply.state) transfers.push(reply.state.buffer);
    self.postMessage(reply, transfers);
  } catch (error) {
    // A trap can leave the entire instance unusable. Ordinary open errors and
    // invalid changes (which can partially apply) invalidate only this graph.
    if (error?.name === "AvengerJavaScriptError") {
      dead = true;
      self.postMessage({ fatal: "javascript" });
      for (const key of sessions.keys()) close(key);
      self.close?.();
    } else if (error instanceof WebAssembly.RuntimeError || kind === "init" || request.version !== version) {
      dead = true;
      self.postMessage({ fatal: kind });
    } else {
      close(id);
      self.postMessage({ version, kind, id, sequence, failed: error?.name === "AvengerWasmError" ? "wasm" : reply.phase ?? kind });
    }
  }
}

function warn(reply, phase, error) {
  if (error instanceof WebAssembly.RuntimeError || error?.name === "AvengerJavaScriptError" || error?.name === "AvengerWasmError") throw error;
  // Keep exception text (which can contain query data) out of DOM events.
  console.warn("avenger-query: graph " + phase + " failed", error);
  if (!reply.warnings.includes(phase)) reply.warnings.push(phase);
}

async function step(session, { inputs, frames, at }, reply) {
  const { graph } = session;
  let warm = false;
  let input = frames.length > 0;
  for (const { view, origin, bytes } of inputs) {
    if (view === undefined) {
      // Apply every change even when an earlier change already needs a run.
      reply.phase = "change";
      const changed = graph.change(bytes, origin);
      input ||= changed;
      session.dirty ||= changed;
      delete reply.phase;
    } else {
      try {
        warm = graph.focus(view, bytes) || warm;
      } catch (error) {
        warn(reply, "focus", error);
      }
    }
  }
  // Either operation can fail after committing a prefix. Reconcile once,
  // without replaying events or running a scheduled statement twice.
  if (frames.length) {
    try {
      session.dirty = (await graph.push(frames)) || session.dirty;
    } catch (error) {
      warn(reply, "push", error);
      session.dirty = true;
    }
  }
  const advance = input && graph.hasInputStatements;
  if (advance || at !== undefined) {
    try {
      const changed = await (advance ? graph.advance(at) : graph.tick(at));
      session.dirty ||= changed;
    } catch (error) {
      warn(reply, "tick", error);
      session.dirty = true;
    }
  }
  if (!session.dirty) {
    // Warming the focus must not consume a pending SQL writer result.
    if (warm) {
      try {
        await graph.warm();
      } catch (error) {
        warn(reply, "warm", error);
      }
    }
    return;
  }
  let charts;
  try {
    charts = await graph.run();
  } catch (error) {
    warn(reply, "run", error);
    return;
  }
  if (!charts) {
    // Retry publication without repeating a tick or consuming the next
    // event batch. The client keeps that gesture together until we finish.
    reply.retry = true;
    return;
  }
  publish(session, charts, reply);
  session.dirty = false;
}

// Keep the comparison snapshot in this heap. Transfer an independent buffer
// for each changed slot, including a null marker if an output disappeared.
function publish(session, charts, reply) {
  if (reply.kind === "step" && charts.length !== session.charts.length) throw Error("output count");
  reply.outputs = [];
  for (const [index, chart] of charts.entries()) {
    const before = session.charts[index];
    if (chart === before) continue;
    if (chart && before && chart.length === before.length && same(chart, before)) continue;
    reply.outputs.push([index, chart?.slice() ?? null]);
  }
  // A SQL selection can restyle a chart without replacing its bytes.
  const before = session.charts.state;
  if (charts.state && (!before || before.length !== charts.state.length || !same(charts.state, before))) {
    reply.state = charts.state.slice();
  }
  session.charts = charts;
  if (reply.outputs.length || reply.state) session.revision++;
}

function same(a, b) {
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

export {};
