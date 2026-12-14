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
  if (!new URL(url, document.baseURI).pathname.endsWith(".gz")) return body;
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

/** Internal adapter shared by createRuntime and the lazy chart element. */
export async function createClient(options = {}) {
  const glue = new URL(options.glue ?? asset("avenger_query_web.js"), document.baseURI).href;
  const workerUrl = new URL(options.worker ?? asset("avenger-query-worker.js"), document.baseURI);
  const library = await import(glue);
  if (!library.ChartGraph) throw TypeError("expected avenger-query-web glue");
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

  function fail(group, phase) {
    if (group.failed) return;
    group.failed = phase;
    groups.delete(group);
    group.fetch.abort();
    group.reject(Error("graph " + phase + " failed"));
    unschedule(group);
    group.inputs = [];
    group.frames = [];
    group.activation = group.retryActivation = undefined;
    group.bytes = undefined;
    ready.delete(group);
    if (group.open && !stopped) enqueue(group); // close after the active request
    if (phase !== "teardown") group.error(phase, false);
  }

  function stop(phase) {
    if (stopped) return;
    stopped = phase;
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
    // Keep the originating view on this side of the worker. Input-only
    // steps must not acknowledge frames held until the next scheduled tick.
    const tick = request.at !== undefined;
    const activation = group?.retryActivation ?? (request.frames?.length || tick ? group.activation : undefined);
    // A periodic graph can receive the events before its next tick.
    if (tick || (request.frames?.length && group.next === undefined)) group.activation = undefined;
    active = { group, request, order, activation };
    try {
      worker.postMessage(request, transfers);
    } catch {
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
    window.addEventListener("pagehide", (event) => {
      if (!event.persisted) return stop("teardown");
      suspended = true;
      if (active) active.activation = undefined;
      for (const group of groups) {
        group.activation = group.retryActivation = undefined;
        cancelWake(group);
        group.tick = false;
      }
    }, { signal: lifetime.signal });
    window.addEventListener("pageshow", (event) => {
      if (!event.persisted) return;
      suspended = false;
      for (const group of groups) schedule(group);
      dispatch();
    }, { signal: lifetime.signal });
  }

  // Connect synchronously so the element can queue interactions with a host
  // chart before the graph has finished loading. Each open owns a new session.
  function connect(source, update, error) {
    const group = {
      id: nextId++, sequence: 0, revision: 0, charts: [], inputs: [], frames: [],
      updated: [], enabled: true, queuedBytes: 0, fetch: new AbortController(),
      update, error,
      writes: new Set(),
      change(bytes, origin, restore = false) { queue(group, bytes, { origin, restore }); },
      applyState(view) {
        if (group.state) view.setState(group.state, { variables: false, modes: false, views: false });
      },
      focus(view, bytes) { queue(group, bytes, { view }); },
      push(frame, origin, interaction) {
        if (group.readsEvents === false) return;
        if (interaction !== undefined) group.activation = { origin, interaction };
        queue(group, frame);
      },
      setActive(enabled) {
        group.enabled = enabled;
        if (enabled) schedule(group);
        else unschedule(group);
      },
      close() { fail(group, "teardown"); },
    };
    group.loaded = new Promise((resolve, reject) => Object.assign(group, { resolve, reject }));
    groups.add(group);
    startWorker();
    if (stopped) fail(group, stopped);
    else readGraph(source, group.fetch.signal).then((bytes) => {
      if (group.failed) return;
      group.bytes = bytes;
      enqueue(group);
    }, () => fail(group, "fetch"));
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
    if (group.framed) discardFrames(group);
  }

  function discardFrames(group) {
    for (const frame of group.frames) group.queuedBytes -= frame.byteLength;
    group.frames = [];
    group.activation = undefined;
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

  function eligible(group) {
    if (group.failed) return group.open;
    if (!group.open) return !!group.bytes;
    return group.retryOrder !== undefined || group.inputs.length || group.tick || (!group.framed && group.frames.length);
  }

  function enqueue(group) {
    // Only put an active group back at the tail after it acknowledges its pass.
    if (!stopped && group !== active?.group && eligible(group)) ready.add(group);
    dispatch();
  }

  function dispatch() {
    if (active || stopped || suspended) return;
    for (const group of ready) {
      ready.delete(group);
      if (!eligible(group)) continue;
      if (group.failed) return send(group, { kind: "close" });
      if (!group.open) {
        const bytes = group.bytes;
        group.bytes = undefined;
        return send(group, { kind: "open", bytes }, [bytes.buffer]);
      }
      const now = performance.now();
      const retry = group.retryOrder !== undefined;
      const due = !retry && (group.tick || (!group.framed && group.enabled && now >= deadline(group)));
      const inputs = group.inputs.splice(0);
      const frames = !retry && (!group.framed || due) ? group.frames.splice(0) : [];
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
      return send(group, { kind: "step", inputs, frames, at: due ? now : undefined }, transfers, order);
    }
  }

  function receive(reply) {
    if (stopped) return;
    if (reply?.fatal) return stop(reply.fatal === "init" ? "init" : "worker");
    if (!active || reply?.version !== version) return stop("protocol");
    const { group, request, order, activation } = active;
    if (reply.id !== request.id || reply.sequence !== request.sequence || reply.kind !== request.kind) {
      return stop("protocol");
    }
    active = undefined;
    if (!group) return dispatch();
    if (reply.failed || reply.kind === "close") {
      group.open = false;
      if (reply.failed) fail(group, reply.failed);
      return dispatch();
    }
    const opening = reply.kind === "open";
    group.open = true;
    if (group.failed) return enqueue(group);
    group.retryOrder = reply.retry ? order : undefined;
    group.retryActivation = reply.retry ? activation : undefined;
    const outputs = reply.outputs ?? [];
    const restyled = reply.state !== undefined;
    if ((opening && (!Array.isArray(reply.outputs) || typeof reply.readsEvents !== "boolean" ||
                     !Array.isArray(reply.writes))) ||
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
      group.update(slots, order, restyled, restore, activation);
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
    enqueue(group);
  }

  return {
    library, connect,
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
    async openGraph(source) {
      if (closed) throw Error("runtime closed");
      if (typeof source !== "string" && !(source instanceof URL) &&
          !(source instanceof Uint8Array) && !(source instanceof ArrayBuffer)) {
        throw TypeError("expected a graph URL or bytes");
      }
      const graph = open(client, source, options.onError, () => graphs.delete(graph));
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

function open(client, source, onError, remove) {
  const views = new Set();
  const listeners = new Set();
  const selections = new Map(), variables = new Map();
  let nextView = 0;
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

  function update(slots, order, restyled, restore, activation) {
    for (const { output, view, id } of views) {
      if (!view) continue;
      const bytes = session.charts[output];
      const replaced = slots.has(output) && bytes;
      try {
        if (replaced) view.setChart(bytes, activation?.origin === id ? { interaction: activation.interaction } : undefined);
        if (replaced || restyled || restore?.has(id)) session.applyState(view);
      } catch {
        error("view", true);
      }
    }
    for (const listener of [...listeners]) {
      for (const output of restyled ? session.charts.keys() : slots) {
        if (!listeners.has(listener)) break;
        publish(listener, output);
      }
    }
  }

  const session = client.connect(source, update, error);

  async function createView(canvas, { output = 0, onChange, onFocus, onEvents, ...options } = {}) {
    check();
    if (!Number.isInteger(output) || !session.charts[output]) throw RangeError("no chart at output " + output);
    const bytes = session.charts[output];
    // Reserve the high half of the u32 focus keys for managed views.
    const id = 0x80000000 + nextView++;
    const entry = { output, id };
    views.add(entry);
    const live = () => views.has(entry) && !session.failed;
    function close() {
      if (!views.delete(entry)) return;
      if (entry.focused && !session.failed) session.focus(id);
      entry.view?.free();
    }
    let view;
    try {
      view = await client.library.ChartView.create(canvas, bytes, {
        reports: "every",
        ...options,
        onChange(change) {
          if (!live()) return;
          if (change.selections.length || change.variables.length) {
            const state = change.bytes.slice();
            const local = change.selections.filter(name => !session.writes.has(name));
            for (const name of local) selections.set(name, state);
            for (const name of change.variables) variables.set(name, state);
            if (local.length || change.variables.length) {
              for (const other of views) {
                if (other === entry || !other.view) continue;
                try {
                  other.view.setState(state, { selections: local, modes: false, views: false });
                } catch {
                  error("view", true);
                }
              }
            }
            session.change(state, id, local.length !== change.selections.length);
          }
          onChange?.(change);
        },
        onFocus(focus) {
          if (!live()) return;
          entry.focused = focus.selection != null;
          session.focus(id, focus.bytes);
          onFocus?.(focus);
        },
        onEvents: session.readsEvents || onEvents ? (frame, interaction) => {
          if (!live()) return;
          session.push(frame, id, interaction);
          onEvents?.(frame);
        } : undefined,
      });
      check();
      // A sibling can change both the output and the linked state while
      // this canvas waits for its GPU device.
      const latest = session.charts[output];
      if (latest && latest !== bytes) view.setChart(latest);
      for (const [name, state] of selections) {
        view.setState(state, { selections: [name], variables: false, modes: false, views: false });
      }
      for (const [name, state] of variables) {
        view.setState(state, { selections: false, variables: [name], modes: false, views: false });
      }
      session.applyState(view);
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
      selections.clear();
      variables.clear();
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
