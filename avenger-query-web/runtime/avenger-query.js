// Browser entry point for baked query graphs. No custom elements or DOM
// observers are installed when a host imports this module.
function asset(name) {
  const url = new URL(name, import.meta.url);
  url.search = new URL(import.meta.url).search;
  return url.href;
}

// Copy even subarrays and shared buffers before transferring ownership.
function copyBytes(bytes) {
  if (bytes instanceof Uint8Array) return new Uint8Array(bytes);
  if (bytes instanceof ArrayBuffer) return new Uint8Array(bytes.slice(0));
  throw TypeError("expected a Uint8Array or ArrayBuffer");
}

async function readGraph(source, signal) {
  if (!(source instanceof URL) && typeof source !== "string") return copyBytes(source);
  const response = await fetch(source, { signal });
  if (!response.ok) throw Error("graph status " + response.status);
  return new Uint8Array(await response.arrayBuffer());
}

/** The response of `url`, decompressed when its name ends in `.gz`. */
async function fetchBody(url) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`cannot load ${url}: status ${response.status}`);
  const body = response.body ?? new Blob([await response.arrayBuffer()]).stream();
  if (!new URL(url, document.baseURI).pathname.endsWith(".gz") ||
      response.headers.get("Content-Encoding") === "gzip") return body;
  return body.pipeThrough(new DecompressionStream("gzip"));
}

// wasm-bindgen owns one instance per glue module. Concurrent runtimes
// share compilation and font registration, but each owns its worker.
const libraries = new WeakMap();
async function initialize(library, url) {
  const wasm = new Response(await fetchBody(url), { headers: { "Content-Type": "application/wasm" } });
  const compiled = WebAssembly.compileStreaming && wasm.body
    ? await WebAssembly.compileStreaming(wasm)
    : await WebAssembly.compile(await wasm.arrayBuffer());
  await library.default({ module_or_path: compiled });
  return compiled;
}

const faces = [
  "Lato-Bold.ttf", "Lato-Light.ttf", "Lato-Regular.ttf", "Lato-Italic.ttf",
  "DejaVuSansMono.ttf", "LeteSansMath.otf", "LeteSansMath-Bold.otf",
];

// Only the host supplies code URLs. Graphs identify functions by ID.
function resolveFunctions({ bridge, functions }) {
  function resolve(path) {
    const url = new URL(path, document.baseURI);
    if (url.origin !== location.origin || url.protocol !== location.protocol) throw Error("expected same-origin JavaScript");
    return url.href;
  }
  return {
    bridge: resolve(bridge),
    entries: Object.entries(functions).map(([id, { url, signature, definition }]) =>
      ({ id, url: resolve(url), signature, definition })),
  };
}

function resolveWasm({ functions, components }) {
  function url(value) {
    if (typeof value !== "string" || !value) throw TypeError("Missing component URL");
    const u = new URL(value, document.baseURI);
    if (!/^https?:$/.test(u.protocol) || u.origin !== location.origin || u.username || u.password) {
      throw TypeError("Expected a same-origin component URL");
    }
    return u.href;
  }
  const resolved = Object.create(null);
  const entries = Object.entries(functions);
  if (!entries.length || entries.length > 1024) throw RangeError("Invalid component count");
  const bindings = entries.map(([id, { digest, definition }]) => {
    if (!/^[0-9a-f]{64}$/.test(id) || !/^[0-9a-f]{64}$/.test(digest) ||
        digest !== Array.from(definition.digest, n => n.toString(16).padStart(2, "0")).join("") ||
        !Object.hasOwn(components, digest)) throw TypeError("Invalid component identity");
    if (!resolved[digest]) {
      const c = components[digest];
      if (!c.bindings || typeof c.bindings !== "object" ||
          Object.values(c.bindings).some(keys => !Array.isArray(keys) ||
            keys.length < 1 || keys.length > 2 || keys.some(k => typeof k !== "string"))) {
        throw TypeError("Invalid component metadata");
      }
      const cores = Object.fromEntries(Object.entries(c.cores).map(([name, core]) => {
        const { memories } = core;
        if (!Number.isSafeInteger(memories) || memories < 0) throw TypeError("Invalid core memory count");
        return [name, { url: url(core.url), memories }];
      }));
      resolved[digest] = { url: url(c.url), cores, bindings: c.bindings };
    }
    return { id, digest, definition };
  });
  if (Object.keys(resolved).length !== Object.keys(components).length) throw Error("Unused component");
  return { functions: bindings, components: resolved };
}


/** Internal adapter shared by createRuntime and the lazy chart element. */
export async function createClient(options = {}) {
  const url = value => new URL(value, document.baseURI);
  const glue = url(options.glue ?? asset("avenger_query_web.js")).href;
  const workerUrl = url(options.worker ?? asset("avenger-query-worker.js"));
  const [library, { ViewGroup }] = await Promise.all([
    import(glue), import(url(options.views ?? asset("avenger-views.js"))),
  ]);
  if (!library.WorkerGraph) throw TypeError("expected avenger-query-web glue");
  let page = libraries.get(library);
  if (!page) {
    const module = initialize(library, options.wasm ?? asset("avenger_query_web_bg.wasm"));
    page = { module, fonts: new Map() };
    libraries.set(library, page);
    module.catch(() => libraries.delete(library));
  }
  const compiled = await page.module;
  const fonts = options.fonts ?? faces.map(name => asset("./fonts/" + name + ".gz"));
  // Fetch faces in parallel, register them in order and share in-flight
  // registrations across runtimes. A failed face can be retried.
  const registrations = [];
  for (const font of fonts) {
    const url = new URL(font, document.baseURI).href;
    if (!page.fonts.has(url)) {
      const file = fetchBody(url).then(body => new Response(body).arrayBuffer());
      const added = Promise.all([registrations.at(-1), file])
        .then(([, bytes]) => library.addFonts(new Uint8Array(bytes)));
      page.fonts.set(url, added);
      added.catch(() => page.fonts.delete(url));
    }
    registrations.push(page.fonts.get(url));
  }
  await Promise.all(registrations);

  const ready = new Set();
  const version = 2;
  let worker;
  let active;
  let stopped;
  let suspended = false;
  let nextId = 1;
  const groups = new Set();
  const lifetime = new AbortController();
  // Order host overrides against input capture, including work that has not
  // reached the worker yet. Request sequence numbers only order dispatches.
  let inputOrder = 0;

  const openBudget = options.wasmOpenTimeout ?? 30000;
  const jsOpenBudget = options.javascriptOpenTimeout ?? 60000;
  const stepBudget = options.wasmStepTimeout ?? 30000;
  for (const ms of [openBudget, jsOpenBudget, stepBudget]) {
    if (!Number.isFinite(ms) || ms <= 0 || ms > 2147483647) throw RangeError("invalid worker timeout");
  }
  let frozen = false;
  function clearDeadline() {
    if (active?.watch) clearTimeout(active.watch.timer);
  }
  function armDeadline(current, resume = false) {
    const watch = current?.watch;
    if (!watch || frozen || suspended) return;
    clearTimeout(watch.timer);
    let delay = watch.elapsed - performance.now();
    if (resume || watch.grace) delay = Math.min(watch.end - Date.now(), delay);
    if (delay <= 0 && !watch.grace) {
      // A queued acknowledgement gets one turn after sleep or restoration.
      watch.grace = true;
      delay = 250;
      watch.end = Date.now() + delay;
      watch.elapsed = performance.now() + delay;
    }
    if (delay <= 0) return stop(watch.phase);
    watch.timer = setTimeout(() => {
      if (current === active) armDeadline(current);
    }, Math.min(2147483647, delay));
  }

  function fail(group, phase) {
    if (group.failed) return;
    group.failed = phase;
    groups.delete(group);
    group.fetch.abort();
    if (active?.group === group && active.request.wasm && !active.executing) {
      worker.postMessage({ version, kind: "abort", id: group.id, sequence: active.request.sequence });
    }
    group.reject(Error("graph " + phase + " failed"));
    unschedule(group);
    group.inputs = [];
    group.frames = [];
    group.tooltips.clear();
    group.tooltipGen.clear();
    group.pendingOpen = undefined;
    ready.delete(group);
    if (group.open && !stopped) enqueue(group); // close after the active request
    if (phase !== "teardown") group.error(phase, false);
  }

  function stop(phase) {
    if (stopped) return;
    stopped = phase;
    clearDeadline();
    worker?.terminate();
    active = undefined;
    ready.clear();
    lifetime.abort();
    for (const group of groups) fail(group, phase);
  }

  function send(group, request, transfers = [], order = 0) {
    request.version = version;
    if (group) {
      request.id = group.id;
      request.sequence = ++group.sequence;
    }
    active = { group, request, order };
    try {
      worker.postMessage(request, transfers);
      // An import can stay pending forever when a module awaits an unresolved promise.
      const opening = request.kind === "open";
      if ((opening && request.javascript?.entries.length) ||
          (group?.wasm && (opening || request.kind === "step" || request.kind === "tooltip"))) {
        const ms = group.wasm ? (opening ? openBudget : stepBudget) : jsOpenBudget;
        const phase = group.wasm ? "wasm-timeout" : "javascript-timeout";
        active.watch = { phase, end: Date.now() + ms, elapsed: performance.now() + ms };
        armDeadline(active);
      }
    } catch (cause) {
      // A host can supply a definition that cannot cross the worker boundary.
      if (request.kind === "open" && cause.name === "DataCloneError") {
        active = undefined;
        fail(group, "open");
        return dispatch();
      }
      stop("post");
    }
  }

  function startWorker() {
    if (worker || stopped) return;
    try {
      worker = new Worker(workerUrl, { type: "module" });
      worker.onmessage = ({ data }) => receive(data);
      worker.onerror = () => stop("worker");
      worker.onmessageerror = () => stop("message");
      send(undefined, { kind: "init", module: compiled, glue });
    } catch {
      return stop("init");
    }
    if (stopped) return;
    const listeners = { signal: lifetime.signal };
    document.addEventListener?.("freeze", () => { frozen = true; clearDeadline(); }, listeners);
    document.addEventListener?.("resume", () => { frozen = false; armDeadline(active, true); }, listeners);
    document.addEventListener?.("visibilitychange", () => armDeadline(active, !document.hidden), listeners);
    window.addEventListener("pagehide", (event) => {
      if (!event.persisted) return stop("teardown");
      suspended = true;
      clearDeadline();
      for (const group of groups) {
        cancelWake(group);
        group.tick = false;
      }
    }, { signal: lifetime.signal });
    window.addEventListener("pageshow", (event) => {
      if (!event.persisted) return;
      suspended = false;
      armDeadline(active, true);
      for (const group of groups) schedule(group);
      dispatch();
    }, { signal: lifetime.signal });
  }

  // Connect synchronously so the element can queue interactions with a host
  // chart before the graph has finished loading. Each open owns a new session.
  function connect(source, { javascript, wasm }, update, error) {
    const modules = wasm && resolveWasm(wasm);
    const bindings = javascript && resolveFunctions(javascript);
    const group = {
      wasm: !!modules, id: nextId++, sequence: 0, revision: 0, charts: [], inputs: [], frames: [],
      tooltips: new Map(), tooltipGen: new Map(),
      updated: [], enabled: true, queuedBytes: 0, fetch: new AbortController(),
      update, error,
      writes: new Set(),
      change(bytes, origin, restore = false) { queue(group, bytes, { origin, restore }); },
      applyState(view) {
        if (group.state) view.setState(group.state, { modes: false, views: false });
      },
      focus(view, bytes) { queue(group, bytes, { view }); },
      push(frame) { if (group.readsEvents !== false) queue(group, frame); },
      tooltip(viewKey, chart, request, deliver) {
        if (group.failed) {
          group.tooltips.delete(viewKey);
          group.tooltipGen.delete(viewKey);
          return;
        }
        if (request == null) {
          group.tooltips.delete(viewKey);
          group.tooltipGen.delete(viewKey);
          return;
        }
        const params = request.params ? copyBytes(request.params) : undefined;
        group.tooltipGen.set(viewKey, request.generation);
        group.tooltips.set(viewKey, {
          viewKey, chart, slot: request.slot, generation: request.generation, params, deliver,
        });
        enqueue(group);
      },
      setActive(enabled) {
        group.enabled = enabled;
        if (enabled) schedule(group);
        else {
          unschedule(group);
          // Finish any gesture already captured by the last disconnected view.
          if (group.inputDriven && group.framed && !group.flushing) enqueue(group);
        }
      },
      close() { fail(group, "teardown"); },
    };
    group.loaded = new Promise((resolve, reject) => Object.assign(group, { resolve, reject }));
    groups.add(group);
    startWorker();
    if (stopped) fail(group, stopped);
    else readGraph(source, group.fetch.signal).then((bytes) => {
      if (group.failed) return;
      group.pendingOpen = { kind: "open", bytes, javascript: bindings, wasm: modules };
      enqueue(group);
    }).catch(() => fail(group, "fetch"));
    return group;
  }

  function cancelWake(group) {
    if (group.animation !== undefined) cancelAnimationFrame(group.animation);
    group.animation = undefined;
    cancelTask(group);
  }

  function cancelTask(group) {
    clearTimeout(group.task);
    group.task = undefined;
  }

  function unschedule(group) {
    cancelWake(group);
    group.tick = false;
    if (group.framed && !group.inputDriven) discardFrames(group);
  }

  function discardFrames(group) {
    for (const frame of group.frames) group.queuedBytes -= frame.byteLength;
    group.frames = [];
  }

  function deadline(group) {
    return Math.max(group.next ?? Infinity, group.ticked === undefined ? 0 : group.ticked + 16);
  }

  // The frame callback arms a task after rendering. Several frames of a slow
  // pass collapse to one signal. No input or time is frozen until dispatch.
  function schedule(group) {
    if (!group.open || !group.enabled || group.failed || suspended) return;
    if (group.framed) {
      if (group.animation !== undefined) return;
      const frame = () => {
        group.animation = requestAnimationFrame(frame);
        if (group.task === undefined) arm(group, 0);
      };
      group.animation = requestAnimationFrame(frame);
    } else if (group.next !== undefined && group.task === undefined && !group.tick &&
               !(active?.group === group && active.request.at !== undefined)) {
      arm(group, Math.max(0, Math.ceil(deadline(group) - performance.now())));
    }
  }

  function arm(group, delay) {
    const task = setTimeout(() => {
      if (task !== group.task) return;
      group.task = undefined;
      if (!group.framed && performance.now() < deadline(group)) return schedule(group);
      group.tickOrder = ++inputOrder;
      group.tick = true;
      enqueue(group);
    }, Math.min(delay, 0x7fffffff));
    group.task = task;
  }

  function waitForFrame(group) {
    return group.framed && (group.enabled || !group.inputDriven);
  }

  function needsStep(group) {
    if (group.retryOrder !== undefined || group.tick) return true;
    if (waitForFrame(group)) return !group.inputDriven && group.inputs.length > 0;
    return group.inputs.length > 0 || group.frames.length > 0;
  }

  function eligible(group) {
    if (group.failed) return group.open;
    if (!group.open) return !!group.pendingOpen;
    return needsStep(group) || group.tooltips.size > 0;
  }

  function enqueue(group) {
    // Only put an active group back at the tail after it acknowledges its pass.
    if (!stopped && group !== active?.group && eligible(group)) ready.add(group);
    dispatch();
  }

  function dispatch() {
    if (active || stopped || suspended) return;
    for (const group of ready) {
      if (group.failed) {
        if (!group.open) {
          ready.delete(group);
          continue;
        }
        ready.delete(group);
        return send(group, { kind: "close" });
      }
      if (!group.open) {
        if (!group.pendingOpen) {
          ready.delete(group);
          continue;
        }
        ready.delete(group);
        const request = group.pendingOpen;
        group.pendingOpen = undefined;
        return send(group, request, [request.bytes.buffer]);
      }
      if (!needsStep(group)) continue;
      ready.delete(group);
      const now = performance.now();
      const retry = group.retryOrder !== undefined;
      const due = !retry && (group.tick || (!group.framed && group.enabled && now >= deadline(group)));
      const inputs = retry && (group.inputDriven || group.readsEvents) ? [] : group.inputs.splice(0);
      const frames = !retry && (!waitForFrame(group) || due) ? group.frames.splice(0) : [];
      if (due) {
        if (!group.tick) group.tickOrder = ++inputOrder;
        group.tick = false;
        group.ticked = now;
        // An earlier tick may be pending between this frame's callback and
        // its task. Consume both together and signal again on the next frame.
        cancelTask(group);
      }
      const transfers = [];
      for (const { bytes } of inputs) if (bytes) transfers.push(bytes.buffer);
      for (const frame of frames) transfers.push(frame.buffer);
      for (const buffer of transfers) group.queuedBytes -= buffer.byteLength;
      // A frame held until the next tick cannot supersede a host override yet.
      const order = Math.max(group.retryOrder ?? 0, inputs.length ? group.inputOrder : 0,
        frames.length ? group.frameOrder : 0, due ? group.tickOrder : 0);
      const at = due || (!retry && !group.framed && group.hasDebouncedStreams && (inputs.length > 0 || frames.length > 0))
        ? now
        : undefined;
      return send(group, { kind: "step", inputs, frames, at }, transfers, order);
    }
    for (const group of ready) {
      if (!group.open || group.failed || !group.tooltips.size) {
        ready.delete(group);
        continue;
      }
      const [key, entry] = group.tooltips.entries().next().value;
      group.tooltips.delete(key);
      if (!group.tooltips.size) ready.delete(group);
      const transfers = entry.params ? [entry.params.buffer] : [];
      send(group, {
        kind: "tooltip",
        chart: entry.chart,
        slot: entry.slot,
        params: entry.params,
      }, transfers);
      if (active) active.tooltip = entry;
      return;
    }
  }

  function receive(reply) {
    if (stopped) return;
    if (reply?.fatal) return stop(["init","javascript"].includes(reply.fatal) ? reply.fatal : "worker");
    if (!active || reply?.version !== version) return stop("protocol");
    const { group, request, order, tooltip } = active;
    if (reply.id !== request.id || reply.sequence !== request.sequence || reply.kind !== request.kind) {
      return stop("protocol");
    }
    if (reply.phase && request.kind === "open" && request.wasm) {
      // A mixed open downloads the component, imports JS, then executes.
      // Each phase owns its timeout until the next correlated acknowledgement.
      const importing = reply.phase === "javascript";
      if (active.executing || (importing
        ? active.importing || !request.javascript?.entries.length
        : reply.phase !== "executing")) return stop("protocol");
      clearDeadline();
      active.importing = importing;
      active.executing = !importing;
      const ms = importing ? jsOpenBudget : stepBudget;
      active.watch = {
        phase: importing ? "javascript-timeout" : "wasm-timeout",
        end: Date.now() + ms, elapsed: performance.now() + ms,
      };
      armDeadline(active);
      return;
    }
    clearDeadline();
    active = undefined;
    if (!group) return dispatch();
    if (reply.kind === "tooltip") {
      if (reply.failed === "wasm") {
        group.open = false;
        fail(group, "wasm");
        return dispatch();
      }
      if (group.failed) {
        if (group.open) enqueue(group);
        else dispatch();
        return;
      }
      if (!(reply.failed || reply.chart === null || reply.chart instanceof Uint8Array)) {
        fail(group, "protocol");
        return dispatch();
      }
      enqueue(group);
      if (tooltip && group.tooltipGen.get(tooltip.viewKey) === tooltip.generation) {
        tooltip.deliver(
          tooltip.generation,
          tooltip.slot,
          reply.failed ? null : reply.chart,
          reply.failed ? "tooltip query failed" : undefined,
        );
      }
      return;
    }
    if (reply.failed || reply.kind === "close") {
      group.open = false;
      if (reply.failed) fail(group, reply.failed);
      return dispatch();
    }
    const opening = reply.kind === "open";
    group.open = true;
    if (group.failed) return enqueue(group);
    group.retryOrder = reply.retry ? order : undefined;
    const outputs = reply.outputs ?? [];
    const restyled = reply.state !== undefined;
    if ((opening && (!Array.isArray(reply.outputs) || typeof reply.readsEvents !== "boolean" ||
                     typeof reply.inputDriven !== "boolean" || !Array.isArray(reply.writes))) ||
        (restyled && !(reply.state instanceof Uint8Array)) ||
        !Array.isArray(outputs) || reply.revision !== group.revision + Number(outputs.length > 0 || restyled) ||
        typeof reply.framed !== "boolean" || !(reply.next === undefined || Number.isFinite(reply.next)) ||
        !Array.isArray(reply.warnings)) {
      return fail(group, "protocol");
    }
    const slots = new Set();
    for (const item of outputs) {
      if (!Array.isArray(item)) return fail(group, "protocol");
      const [index, chart] = item;
      if (!Number.isInteger(index) || index < 0 || slots.has(index) ||
          (opening ? index !== slots.size : index >= group.charts.length) ||
          !(chart === null || chart instanceof Uint8Array)) return fail(group, "protocol");
      slots.add(index);
    }
    for (const [index, chart] of outputs) {
      group.charts[index] = chart;
      if (!opening) group.updated[index] = order;
    }
    if (restyled) group.state = reply.state;
    group.revision = reply.revision;
    if (opening || group.framed !== reply.framed || group.next !== reply.next) {
      cancelWake(group);
      group.tick = false;
      group.framed = reply.framed;
      group.next = reply.next;
    }
    if (opening) {
      group.writes = new Set(reply.writes);
      group.readsEvents = reply.readsEvents;
      group.hasTooltips = !!reply.hasTooltips;
      group.inputDriven = reply.inputDriven;
      group.hasDebouncedStreams = !!reply.hasDebouncedStreams;
      if (!group.readsEvents) discardFrames(group);
      group.resolve();
    }
    schedule(group);
    enqueue(group);
    // Deliver in this task. The view schedules its own draw.
    // A local clear can hide a SQL clause even when the graph reports no
    // change. Restore only the views whose gestures this pass acknowledged.
    const restore = !reply.retry && group.state && request.inputs?.some(input => input.restore)
      ? new Set(request.inputs.filter(input => input.restore).map(input => input.origin))
      : undefined;
    if (!group.failed && (restyled || restore || (!opening && slots.size))) {
      group.update(slots, order, restyled, restore);
    }
    for (const phase of reply.warnings) {
      if (group.failed) break;
      group.error(phase, true);
    }
  }

  // Retain ordering, including clears and multi-name changes. Limit the backlog
  // of a stalled worker, never the number of events in a valid pass.
  function queue(group, bytes, input) {
    if (group.failed) return;
    if (group.queuedBytes + (bytes?.byteLength ?? 0) > 64 * 1024 * 1024 ||
        group.inputs.length + group.frames.length >= 65536) {
      return fail(group, "overflow");
    }
    const copy = input?.view !== undefined && bytes === undefined ? undefined : copyBytes(bytes);
    group.queuedBytes += copy?.byteLength ?? 0;
    if (input) {
      group.inputOrder = ++inputOrder;
      group.inputs.push({ ...input, bytes: copy });
    } else {
      group.frameOrder = ++inputOrder;
      group.frames.push(copy);
    }
    // One view update can emit events, focus and a widget change in that order.
    if (!group.inputDriven) return enqueue(group);
    if (!group.flushing) {
      group.flushing = true;
      queueMicrotask(() => {
        group.flushing = false;
        enqueue(group);
      });
    }
  }

  return {
    library, ViewGroup, connect,
    get order() { return inputOrder; },
    close() { stop("teardown"); },
  };
}

/** Load the drawing library and fonts. The first graph starts the worker. */
export async function createRuntime(options = {}) {
  const client = await createClient(options);
  const graphs = new Set();
  let closed = false;
  return {
    async openGraph(source, { javascript, wasm } = {}) {
      if (closed) throw Error("runtime closed");
      if (typeof source !== "string" && !(source instanceof URL) &&
          !(source instanceof Uint8Array) && !(source instanceof ArrayBuffer)) {
        throw TypeError("expected a graph URL or bytes");
      }
      const graph = open(client, source, javascript, wasm, options.onError, () => graphs.delete(graph));
      graphs.add(graph);
      try {
        await graph.loaded;
        return graph.finish();
      } catch (error) {
        graph.api.close();
        throw error;
      }
    },
    close() {
      if (closed) return;
      closed = true;
      client.close();
      for (const graph of graphs) graph.api.close();
    },
  };
}

function open(client, source, javascript, wasm, onError, remove) {
  const group = new client.ViewGroup(() => error("view", true));
  const views = group.elements;
  const listeners = new Set();
  let closed = false;

  // Until the caller owns the handle, failures reject openGraph instead.
  let opened = false;
  function error(phase, recoverable) {
    if (!opened || closed) return;
    const message = "graph " + phase + " failed";
    if (!onError) return console.warn("avenger-query: " + message);
    try {
      onError({ graph: api, phase, recoverable, message });
    } catch (cause) {
      console.error(cause);
    }
  }

  function check() {
    if (closed) throw Error("graph closed");
    if (session.failed) throw Error("graph " + session.failed + " failed");
  }

  function publish(listener, output) {
    // A subscriber may retain, edit or transfer the chart.
    try {
      listener({ output, bytes: session.charts[output]?.slice() ?? null, state: session.state?.slice() });
    } catch (cause) {
      console.error(cause);
    }
  }

  function update(slots, order, restyled, restore) {
    group.update(slots, order, restyled, restore);
    for (const listener of [...listeners]) {
      for (const output of restyled ? session.charts.keys() : slots) {
        if (!listeners.has(listener)) break;
        publish(listener, output);
      }
    }
  }

  const session = client.connect(source, { javascript, wasm }, update, error);
  group.session = session;

  async function createView(canvas, { output = 0, onChange, onFocus, onEvents, onTooltipRequest, ...options } = {}) {
    check();
    if (!Number.isInteger(output) || !session.charts[output]) throw RangeError("no chart at output " + output);
    const bytes = session.charts[output];
    const entry = { output: () => output };
    views.add(entry);
    const live = () => views.has(entry) && !session.failed;
    function close() {
      if (!views.delete(entry)) return;
      session.tooltip(entry, output, null);
      group.focus(entry);
      entry.view?.free();
    }
    let view;
    try {
      view = await client.library.ChartView.create(canvas, bytes, {
        reports: "every",
        ...options,
        onChange(change) {
          if (!live()) return;
          group.change(entry, change);
          onChange?.(change);
        },
        onFocus(focus) {
          if (!live()) return;
          group.focus(entry, focus);
          onFocus?.(focus);
        },
        onEvents: session.readsEvents || onEvents ? frame => {
          if (!live()) return;
          session.push(frame);
          onEvents?.(frame);
        } : undefined,
        onTooltipRequest(request) {
          if (!live()) return;
          session.tooltip(entry, output, request, (generation, slot, chart, error) => {
            if (live() && entry.view) entry.view.setTooltipReply(generation, slot, chart, error);
          });
          onTooltipRequest?.(request);
        },
      });
      check();
      // A sibling can change both the output and the linked state while
      // this canvas waits for its GPU device.
      const latest = session.charts[output];
      if (latest && latest !== bytes) view.setChart(latest);
      group.apply(view);
      // Publish the view only after catch-up. Until then this call owns it,
      // even if close() removes the pending entry.
      check();
      entry.view = view;
      return { view, close };
    } catch (cause) {
      close();
      view?.free();
      throw cause;
    }
  }

  const api = {
    createView,
    get readsEvents() { return session.readsEvents; },
    onUpdate(listener) {
      check();
      if (typeof listener !== "function") throw TypeError("expected an update listener");
      listeners.add(listener);
      for (const output of session.charts.keys()) {
        if (!listeners.has(listener)) break;
        publish(listener, output);
      }
      return () => listeners.delete(listener);
    },
    change(bytes, view = 0) {
      check();
      if (!Number.isInteger(view) || view < 0 || view >= 0x80000000) throw RangeError("invalid view ID");
      session.change(bytes, view);
    },
    focus(view, bytes) {
      check();
      if (!Number.isInteger(view) || view < 0 || view >= 0x80000000) throw RangeError("invalid view ID");
      session.focus(view, bytes);
    },
    push(frame) { check(); session.push(frame); },
    close() {
      if (closed) return;
      closed = true;
      session.close();
      session.charts.length = 0;
      session.state = undefined;
      group.selections.clear();
      listeners.clear();
      for (const entry of views) entry.view?.free();
      views.clear();
      remove();
    },
  };
  return {
    loaded: session.loaded, api,
    finish() {
      check();
      opened = true;
      return api;
    },
  };
}
