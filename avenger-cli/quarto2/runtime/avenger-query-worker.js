// One module worker per runtime. A request owns the graph across every await.
// Publish chart bytes and SQL selection state together after a successful run.
const version = 2;
const sessions = new Map();
let library;

// Only the embedding host supplies URLs. The graph carries definition IDs.
const cores = new Map();
let coreBytes = 0;
async function fetchCore(url, signal) {
  const response = await fetch(url, { mode: "same-origin", redirect: "error", signal });
  if (!response.ok) throw Error("Component core download failed");
  let bytes = new Uint8Array(await response.arrayBuffer());
  if (bytes[0] === 31 && bytes[1] === 139) {
    const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"));
    bytes = new Uint8Array(await new Response(stream).arrayBuffer());
  }
  if (bytes[0] !== 0 || bytes[1] !== 97 || bytes[2] !== 115 || bytes[3] !== 109) {
    throw Error("Invalid component core");
  }
  return { module: await WebAssembly.compile(bytes), size: bytes.byteLength };
}

function compiled(url, signal) {
  let entry = cores.get(url);
  if (entry) {
    cores.delete(url);
    cores.set(url, entry);
  } else {
    entry = { size: 0, pending: fetchCore(url, signal) };
    // An aborted compile can still resolve. A later graph must never pick
    // up its rejected promise or resurrect an evicted entry.
    const remove = () => { if (cores.get(url) === entry) cores.delete(url); };
    signal.addEventListener("abort", remove, { once: true });
    cores.set(url, entry);
    entry.pending.then(({size}) => {
      signal.removeEventListener("abort", remove);
      if (cores.get(url) !== entry) return;
      entry.size = size;
      coreBytes += size;
      while (cores.size > 32 || coreBytes > 64 * 1024 * 1024) {
        const [key, first] = cores.entries().next().value;
        cores.delete(key);
        coreBytes -= first.size;
      }
    }, remove);
  }
  return entry.pending;
}

async function loadComponent({ url, cores, bindings }, signal) {
  const [glue, modules] = await Promise.all([
    import(url),
    Promise.all(Object.entries(cores).map(async ([name, core]) =>
      [name, (await compiled(core.url, signal)).module])),
  ]);
  if (typeof glue.instantiate !== "function") throw Error("Expected component factory");
  const compiledCores = new Map(modules);
  const counts = new Map(modules.map(([name, module]) => [module, cores[name].memories]));
  return () => {
    const memories = new Set();
    let expected = 0;
    const instance = glue.instantiate(name => {
      if (!compiledCores.has(name)) throw Error("Missing component core");
      return compiledCores.get(name);
    }, {}, (module, imports) => {
      // A factory can instantiate one compiled module several times.
      expected += counts.get(module) ?? Infinity;
      const core = new WebAssembly.Instance(module, imports);
      for (const exp of Object.values(core.exports)) {
        if (exp instanceof WebAssembly.Memory) memories.add(exp);
      }
      return core;
    });
    if (typeof instance.then === "function") throw Error("Expected synchronous component");
    return (path, args) => {
      if (path === undefined) {
        // A private memory can grow without the worker observing it.
        if (memories.size !== expected) return Infinity;
        let size = 0;
        for (const memory of memories) size += memory.buffer.byteLength;
        return size;
      }
      const keys = bindings[path];
      if (!Array.isArray(keys) || keys.length < 1 || keys.length > 2) throw Error("Invalid component binding");
      const fn = keys.reduce((value, key) => {
        if (!Object.hasOwn(value, key)) throw Error("Unknown component export");
        return value[key];
      }, instance);
      return fn(...args);
    };
  };
}

async function loadWasm({ functions, components }, signal) {
  const definitions = Object.create(null);
  const factories = new Map();
  const loaded = new Map();
  for (const { id, digest, definition } of functions) {
    if (!loaded.has(digest)) loaded.set(digest, loadComponent(components[digest], signal));
    definitions[id] = definition;
  }
  await Promise.all(Array.from(loaded.values()));
  for (const { id, digest } of functions) factories.set(id, await loaded.get(digest));
  return [JSON.stringify(definitions), factories];
}

// There is one active request. All in-flight core loads belong to it,
// even when multiple definitions share a component. A queued graph only
// observes completed cache entries.
let loading;
async function openGraph(request) {
  const { id, sequence, wasm } = request;
  if (!wasm) return openPublished(request);
  const controller = new AbortController();
  loading = { id, sequence, controller };
  const { signal } = controller;
  const aborted = new Promise((_, reject) => {
    signal.addEventListener("abort", () => reject(signal.reason), { once: true });
  });
  try {
    return await Promise.race([openPublished(request, signal), aborted]);
  } finally {
    loading = undefined;
    controller.abort();
  }
}

async function openPublished({ bytes, javascript, wasm, id, sequence }, signal) {
  if (!javascript && !wasm) return new library.WorkerGraph(bytes);
  {
    const required = JSON.parse(library.WorkerGraph.functionIds(bytes));
    for (const [ids, entries] of [[required.wasm, wasm?.functions ?? []], [required.javascript, javascript?.entries ?? []]]) {
      const actual = entries.map(e => e.id).sort();
      if (actual.length !== ids.length || actual.some((id, i) => id !== ids[i])) {
        throw Error("wrong graph bindings");
      }
    }
  }
  const describe = entries => JSON.stringify(Object.fromEntries(
    (entries ?? []).map(({ id, definition }) => [id, definition])));
  const tables = JSON.parse(library.WorkerGraph.checkBindings(describe(javascript?.entries), describe(wasm?.functions)));
  for (const {id, signature} of javascript?.entries ?? []) {
    if (Object.hasOwn(tables,id) && signature !== tables[id]) throw Error("wrong table signature");
  }
  const bindings = wasm ? await loadWasm(wasm, signal) : ["{}", new Map()];
  signal?.throwIfAborted();
  const functions = new Map();
  const definitions = Object.create(null);
  if (javascript?.entries.length) {
    if (wasm) self.postMessage({ version, kind: "open", id, sequence, phase: "javascript" });
    const { bridge, entries } = javascript;
    const [{ default: bind }, modules] = await Promise.all([
      import(bridge), Promise.all(entries.map(entry => import(entry.url))),
    ]);
    signal?.throwIfAborted();
    for (const [i, { id, signature, definition }] of entries.entries()) {
      if (definition.kind === "Table") {
        const readers = new Map(JSON.parse(signature).map(key => [key, bind(key)]));
        functions.set(id, (input, key) => readers.get(key)(modules[i], input));
      } else {
        const invoke = bind(signature);
        functions.set(id, input => invoke(modules[i], input));
      }
      definitions[id] = definition;
    }
  }
  if (wasm) self.postMessage({ version, kind: "open", id, sequence, phase: "executing" });
  return library.WorkerGraph.openPublished(bytes, JSON.stringify(definitions), functions, ...bindings);
}

let dead = false;
let tail = Promise.resolve();

self.onmessage = ({ data }) => {
  // Bypass the serialized queue so an outstanding fetch can be stopped.
  if (data?.kind === "abort") {
    if (loading && data.version === version && data.id === loading.id && data.sequence === loading.sequence) {
      loading.controller.abort();
    }
    return;
  }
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
      reply.hasTooltips = !!graph.hasTooltips;
      reply.inputDriven = graph.hasInputStatements;
      reply.hasDebouncedStreams = !!graph.hasDebouncedStreams;
      reply.writes = graph.writes;
      publish(session, await graph.run(), reply);
      reportStreamErrors(session, reply);
    } else if (kind === "step") {
      await step(sessions.get(id), request, reply);
    } else if (kind === "tooltip") {
      const session = sessions.get(id);
      if (!session) {
        self.postMessage({ version, kind, id, sequence, failed: "tooltip" });
        return;
      }
      try {
        const chart = await session.graph.tooltip(request.chart, request.slot, request.params);
        self.postMessage(
          { version, kind, id, sequence, chart: chart ?? null },
          chart ? [chart.buffer] : [],
        );
        return;
      } catch (error) {
        if (error instanceof WebAssembly.RuntimeError || error?.name === "AvengerJavaScriptError" || error?.name === "AvengerWasmError") {
          throw error;
        }
        console.warn("avenger-query: graph tooltip failed", error);
        self.postMessage({ version, kind, id, sequence, failed: "tooltip" });
        return;
      }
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

// An accepted prefix can fault a producer even when the update rejects a later frame.
function reportStreamErrors(session, reply) {
  for (const message of session.graph.streamErrors ?? []) {
    session.streamErrors ??= new Set();
    if (session.streamErrors.has(message)) continue;
    session.streamErrors.add(message);
    // Like other graph errors, send a phase to the page, not the query data.
    warn(reply, "stream", message);
  }
}

async function step(session, { inputs, frames, at }, reply) {
  const { graph } = session;
  let warm = false;
  let input = !!session.pendingInput;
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
  // Submit the entire delivery once, even if only a disabled timer is
  // listening. Never publish a partial model or replay an accepted prefix.
  try {
    const changed = await graph.update(frames, at, input);
    if (changed) reportStreamErrors(session, reply);
    session.pendingInput = false;
    session.dirty ||= changed;
  } catch (error) {
    // IPC decoding can reject the envelope before the graph saw the
    // widget changes. Keep their wake-up, never replay the frames.
    session.pendingInput = input;
    reportStreamErrors(session, reply);
    warn(reply, frames.length ? "push" : "tick", error);
    session.dirty = true;
    return;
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
