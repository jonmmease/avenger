import { session, runtime } from "./session.mjs";

const stale = () => new DOMException("Superseded editor request", "AbortError");

export async function openProject(name, initial, { onSchemas = () => {}, onError = () => {} } = {}) {
  let files = { ...initial };
  const lifetime = new AbortController();
  let assets = runtime(lifetime.signal);
  assets.catch(() => {}); // Both workers report startup failures independently.
  let revision = 0;
  let language;
  let query;
  let scripts;
  let modules;
  let schemas;
  let schemaRevision = 0;
  const closed = () => lifetime.signal.throwIfAborted();

  function openLanguage() {
    const text = Object.fromEntries(Object.keys(files).map(path => [
      path, /(?:^|\/)avenger\.toml$|\.av\.(sql|qmd)$|\.(css|m?js|wasm)$/.test(path) ? files[path] : "",
    ]));
    const worker = session("language", assets, { name, files: text, schemas }, onError);
    language = worker;
    return worker.opened.then(info => {
      if (language !== worker) throw stale();
      scripts = info.charts;
      modules = info.modules;
      return info;
    });
  }

  function openQuery() {
    const worker = session("query", assets, { name, files: { ...files } }, onError);
    const state = { worker, edits: new Map(), loading: null, preview: null, queued: null };
    query = state;
    worker.opened.catch(() => {});
    return state;
  }

  async function publish(state, bytes, version) {
    if (query !== state || version !== revision) return;
    schemas = bytes;
    const owner = language;
    try {
      const affected = await owner.request("schemas", [bytes]);
      if (owner === language && state === query && affected.length) {
        schemaRevision++;
        onSchemas(affected);
      }
    } catch (error) {
      if (owner === language && !owner.closed && error.name !== "AbortError") onError(error);
    }
  }

  // Queue one batch of edits behind the running command. Retain the newest
  // text of every changed module even when a preview is superseded.
  function pump(state) {
    if (state !== query || state.loading || state.preview) return;
    if (state.edits.size || state.initial) {
      const version = revision;
      const edits = Array.from(state.edits);
      state.edits.clear();
      state.initial = false;
      state.loading = state.worker.request("load", edits);
      state.loading.then(bytes => {
        void publish(state, bytes, version);
      }, error => {
        if (state !== query) return;
        for (const [path, text] of edits) {
          if (!state.edits.has(path)) state.edits.set(path, text);
        }
        state.queued?.reject(error);
        state.queued = null;
        if (!state.worker.closed) onError(error);
      }).finally(() => {
        state.loading = null;
        if (revision !== version || state.queued) pump(state);
      });
      return;
    }
    const next = state.queued;
    if (!next) return;
    state.queued = null;
    state.preview = next;
    state.worker.request("preview", [next.path, files[next.path]]).then(next.resolve, next.reject)
      .finally(() => {
        state.preview = null;
        pump(state);
      });
  }

  function discover(state) {
    state.initial = true;
    pump(state);
  }

  function cancel(state) {
    state.queued?.reject(stale());
    state.queued = null;
    if (state.preview) {
      state.preview.reject(stale());
      state.worker.cancelPreview();
    }
  }

  function close() {
    if (lifetime.signal.aborted) return;
    lifetime.abort();
    const state = query;
    query = null;
    if (state) {
      cancel(state);
      state.worker.close();
    }
    language?.close();
    language = undefined;
    schemas = undefined;
    files = undefined;
    assets = undefined;
  }

  try {
    const start = openLanguage();
    openQuery();
    await start;
    discover(query);
  } catch (error) {
    close();
    throw error;
  }

  return {
    chartScripts: () => [...scripts],
    modules: () => [...modules],
    async setText(path, text) {
      closed();
      if (/\.m?js$/.test(path) && Object.hasOwn(files, path)) {
        revision++;
        files[path] = text;
        language.close();
        cancel(query);
        query.worker.close();
        schemas = undefined;
        const ready = openLanguage();
        const state = openQuery();
        discover(state);
        await Promise.all([ready, state.worker.opened]);
        return;
      }
      if (!modules.includes(path) && !scripts.includes(path)) throw Error("Unknown project script");
      revision++;
      files[path] = text;
      const changed = language.request("edit", [path, text]);
      cancel(query);
      query.edits.set(path, text);
      pump(query);
      await changed;
    },
    async language(method, ...args) {
      closed();
      if (method === "edit" || method === "schemas") throw Error("Invalid language request");
      const owner = language;
      const version = revision;
      const schema = schemaRevision;
      let result = await owner.request(method, args);
      if (version !== revision || owner !== language) throw stale();
      if (schema !== schemaRevision) {
        result = await owner.request(method, args);
        if (version !== revision || owner !== language) throw stale();
      }
      return result;
    },
    async charts(path) {
      closed();
      if (!scripts.includes(path)) throw Error("Unknown chart script");
      cancel(query);
      return new Promise((resolve, reject) => {
        query.queued = { path, resolve, reject };
        pump(query);
      });
    },
    async restartLanguage() {
      closed();
      language.close();
      await openLanguage();
    },
    async restartQuery() {
      closed();
      cancel(query);
      query.worker.close();
      schemas = undefined;
      const state = openQuery();
      void publish(state, new TextEncoder().encode("[]"), revision);
      discover(state);
      await state.worker.opened;
    },
    close,
  };
}
