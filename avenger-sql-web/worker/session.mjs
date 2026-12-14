// This function runs inside a sandboxed frame with a unique opaque origin.
// Only the fixed runtime crosses this channel. Project text stays on the RPC port.
function supervisor() {
  if (self.origin !== "null" || self === parent) return;
  const { port1, port2 } = new MessageChannel();
  parent.postMessage("avenger-sql-ready", "*", [port2]);
  port1.onmessage = ({ data, ports }) => {
    const url = URL.createObjectURL(data.script);
    try {
      const worker = new Worker(url);
      worker.onerror = worker.onmessageerror = () => port1.postMessage("failed");
      worker.postMessage(data.init, ports);
      port1.onmessage = () => {
        worker.terminate();
        URL.revokeObjectURL(url);
      };
    } catch {
      port1.postMessage("failed");
    }
  };
}

async function verified(name, hash, signal) {
  const response = await fetch(new URL(name, import.meta.url), { signal, redirect: "error" });
  if (!response.ok) throw Error("Cannot load " + name);
  const bytes = await response.arrayBuffer();
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  if (Array.from(new Uint8Array(digest)).join() !== hash.join()) throw Error("SQL runtime version mismatch");
  return new Blob([bytes], { type: name.endsWith(".js") ? "text/javascript" : "application/wasm" });
}

// The packager writes digests for the two resources into this module.
const hashes = /* ASSET_DIGESTS */ null;

export async function runtime(signal) {
  const [script, wasm] = await Promise.all([
    verified("sql-worker.js", hashes.script, signal),
    verified("avenger_sql_web_bg.wasm", hashes.wasm, signal),
  ]);
  return { script, wasm };
}

// A new pair of ports for every worker generation prevents replies
// from crossing restarts. A failed session rejects every outstanding request.
export function session(role, assets, init, onFailure) {
  const frame = document.createElement("iframe");
  frame.hidden = true;
  frame.sandbox = "allow-scripts";
  const nonce = crypto.randomUUID().replaceAll("-", "");
  const policy = "default-src 'none'; script-src 'nonce-" + nonce + "' 'wasm-unsafe-eval'; worker-src blob:; connect-src 'none'";
  frame.srcdoc = '<meta http-equiv="Content-Security-Policy" content="' + policy +
    '"><script nonce="' + nonce + '">(' + supervisor.toString() + ')()</script>';
  const { port1, port2 } = new MessageChannel();
  const controller = new AbortController();
  const { signal } = controller;
  const waiting = new Map();
  let control;
  let sequence = 0;
  let ready;
  let activePreview;
  const opened = new Promise((resolve, reject) => { ready = { resolve, reject }; });
  const timer = setTimeout(() => fail(Error(role + " worker startup timed out")), 90000);

  function close(error = new DOMException("Worker closed", "AbortError")) {
    if (signal.aborted) return;
    clearTimeout(timer);
    controller.abort(error);
    control?.postMessage("close");
    control?.close();
    port1.close();
    port2.close();
    frame.remove();
    ready.reject(error);
    for (const entry of waiting.values()) {
      clearTimeout(entry.timer);
      entry.reject(error);
    }
    waiting.clear();
  }

  function fail(error = Error(role + " worker failed")) {
    if (signal.aborted) return;
    close(error);
    onFailure(error);
  }

  async function start(event) {
    if (event.source !== frame.contentWindow || event.origin !== "null" ||
        event.data !== "avenger-sql-ready" || control || !event.ports[0]) return;
    control = event.ports[0];
    control.onmessage = control.onmessageerror = () => fail();
    try {
      const { script, wasm } = await assets;
      signal.throwIfAborted();
      control.postMessage({ script, init: { ...init, version: 1, role, wasm } }, [port2]);
    } catch (error) {
      fail(error);
    }
  }
  window.addEventListener("message", start, { signal });
  port1.onmessageerror = () => fail();
  port1.onmessage = ({ data }) => {
    if (signal.aborted) return;
    if (data.fatal) return fail(Error(data.error || role + " worker failed"));
    if (data.ready) {
      clearTimeout(timer);
      ready.resolve(data);
      return;
    }
    const entry = waiting.get(data.id);
    if (!entry) return;
    clearTimeout(entry.timer);
    waiting.delete(data.id);
    if (activePreview === data.id) activePreview = undefined;
    if (data.error) entry.reject(Error(data.error));
    else entry.resolve(data.value);
  };
  document.body.append(frame);

  async function request(method, args) {
    // Reserve the ID before yielding. An edit in this turn can supersede a
    // preview before it has reached the worker.
    const id = ++sequence;
    if (method === "preview") activePreview = id;
    await opened;
    signal.throwIfAborted();
    if (method === "preview" && activePreview !== id) {
      throw new DOMException("Preview cancelled", "AbortError");
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => fail(Error(role + " worker timed out")), 90000);
      waiting.set(id, { resolve, reject, timer });
      try {
        port1.postMessage({ id, method, args });
      } catch (error) {
        clearTimeout(timer);
        waiting.delete(id);
        reject(error);
      }
    });
  }
  function cancelPreview() {
    activePreview = undefined;
  }
  return { opened, request, cancelPreview, close, get closed() { return signal.aborted; } };
}
