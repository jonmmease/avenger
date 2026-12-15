// One module worker per runtime. A request owns the graph across every await.
// Publish chart bytes and SQL selection state together after a successful run.
function runWorker(endpoint, isolated) {
  const version = 2;
  const sessions = new Map();
  let library;
  let dead = false;
  let tail = Promise.resolve();

  endpoint.onmessage = ({ data }) => {
    tail = tail.then(() => respond(data)).catch(() => endpoint.postMessage({ fatal: "worker" }));
  };
  endpoint.onmessageerror = () => endpoint.postMessage({ fatal: "message" });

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
        if (isolated) {
          library = isolated.library;
          if (request.wasm.length !== request.raw.length ||
              await isolated.hash(request.wasm) !== request.raw.digest) throw Error("publication wasm");
          await library.default({ module_or_path: request.wasm });
        } else {
          library = await import(request.glue);
          await library.default({ module_or_path: request.module });
        }
      } else if (kind === "open") {
        let graph;
        if (isolated) {
          const { digest, ids } = request.approval;
          if (await isolated.hash(request.bytes) !== digest) throw Error("publication graph");
          const descriptors = Object.fromEntries(ids.map(id => [id, isolated.definitions[id]]));
          graph = ids.length ? library.WorkerGraph.openApproved(request.bytes, digest,
            JSON.stringify(descriptors), isolated.functions) : new library.WorkerGraph(request.bytes);
        } else {
          graph = new library.WorkerGraph(request.bytes);
        }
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
      endpoint.postMessage(reply, transfers);
    } catch (error) {
      // A trap can leave the entire instance unusable. Ordinary open errors and
      // invalid changes (which can partially apply) invalidate only this graph.
      if (error?.name === "AvengerJavaScriptError") {
        dead = true;
        endpoint.postMessage({ fatal: "javascript" });
        for (const key of sessions.keys()) close(key);
        endpoint.close?.();
      } else if (error instanceof WebAssembly.RuntimeError || kind === "init" || request.version !== version) {
        dead = true;
        endpoint.postMessage({ fatal: kind });
      } else {
        close(id);
        endpoint.postMessage({ version, kind, id, sequence, failed: reply.phase ?? kind });
      }
    }
  }

  function warn(reply, phase, error) {
    if (error instanceof WebAssembly.RuntimeError || error?.name === "AvengerJavaScriptError") throw error;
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

}

export {};
runWorker(self, null);
