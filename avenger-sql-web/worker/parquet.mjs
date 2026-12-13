// The host supplies this catalog independently of the project. The port carries
// file IDs and byte offsets only. Reopening the catalog creates a new snapshot.
const chunk = 4 * 1024 * 1024;
const requestLimit = 256 * 1024 * 1024;
const cacheLimit = 32 * 1024 * 1024;
const options = {
  mode: "cors", credentials: "omit", referrerPolicy: "no-referrer",
  redirect: "error", cache: "no-store",
};

function requireRead(ok, message) {
  if (!ok) throw new Error(message);
}

async function describe({ path, url }, id, signal) {
  const source = new URL(url);
  requireRead(source.protocol === "https:" && !source.username && !source.password && !source.hash,
    "Use a credential-free HTTPS URL");
  const response = await fetch(source, { ...options, method: "HEAD", signal });
  const tag = response.headers.get("etag");
  const size = Number(response.headers.get("content-length"));
  requireRead(response.ok && !response.headers.has("content-encoding") &&
    Number.isSafeInteger(size) && size > 0 && /^"[\x21\x23-\x7e\x80-\xff]*"$/.test(tag),
    "The source must expose its size and a strong ETag for uncompressed HTTP delivery");
  return { source, tag, descriptor: { path, id, size } };
}

async function read(file, start, end, signal) {
  const response = await fetch(file.source, {
    ...options, signal,
    headers: { Range: "bytes=" + start + "-" + (end - 1), "If-Match": file.tag },
  });
  const headers = response.headers;
  const reader = response.body?.getReader();
  try {
    if (response.status === 412 || (response.status === 206 && headers.get("etag") !== file.tag)) {
      file.expired = true;
      throw new Error("File version changed");
    }
    requireRead(response.status === 206 && reader && !headers.has("content-encoding") &&
      headers.get("content-range") === "bytes " + start + "-" + (end - 1) + "/" + file.descriptor.size &&
      (!headers.has("content-length") || Number(headers.get("content-length")) === end - start),
      "Invalid Parquet range response");
    const result = new Uint8Array(end - start);
    let offset = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      requireRead(offset + value.length <= result.length, "Oversized response");
      result.set(value, offset);
      offset += value.length;
    }
    requireRead(offset === result.length, "Truncated response");
    return result;
  } finally {
    await reader?.cancel().catch(() => {});
  }
}

// One port and one cache per query worker. The host revokes both on disposal.
export async function serveParquet(catalog, port, signal) {
  const stop = new AbortController();
  const lifetime = AbortSignal.any([signal, stop.signal]);
  const files = [];
  const cache = new Map();
  let cached = 0;
  let active = 0;
  let allocated = 0;
  let last = 0;
  let issued = 0;
  let interval = performance.now();
  const pending = new Map();
  const close = () => {
    signal.removeEventListener("abort", close);
    port.onmessage = null;
    stop.abort();
    port.close();
    cache.clear();
    pending.clear();
  };
  signal.throwIfAborted();
  signal.addEventListener("abort", close, { once: true });
  try {
    for (const item of catalog) {
      files.push(await describe(item, files.length, AbortSignal.any([lifetime, AbortSignal.timeout(30000)])));
    }
  } catch (error) {
    close();
    throw error;
  }

  async function range(file, start, end, signal) {
    const key = file.descriptor.id + ":" + start + ":" + end;
    if (cache.has(key)) return cache.get(key);
    const bytes = await read(file, start, end, signal);
    signal.throwIfAborted();
    if (!cache.has(key)) {
      while (cached + bytes.length > cacheLimit) {
        const oldest = cache.keys().next().value;
        cached -= cache.get(oldest).length;
        cache.delete(oldest);
      }
      cache.set(key, bytes);
      cached += bytes.length;
    }
    return bytes;
  }

  port.onmessage = async ({ data }) => {
    if (lifetime.aborted) return;
    const { request, id, start, end, cancel } = data ?? {};
    if (!Number.isSafeInteger(request)) return;
    if (cancel === true) {
      pending.get(request)?.abort();
      return;
    }
    if (performance.now() - interval >= 1000) {
      interval = performance.now();
      issued = 0;
    }
    const file = Number.isSafeInteger(id) && files[id];
    const length = Number.isSafeInteger(end) && Number.isSafeInteger(start) ? end - start : 0;
    if (!file || file.expired || request <= last || !Number.isSafeInteger(start) || !Number.isSafeInteger(end) ||
        start < 0 || end > file.descriptor.size || end <= start || length > requestLimit ||
        allocated + length > requestLimit || active >= 16 || ++issued > 1024) {
      port.postMessage({ request, error: "Read denied" });
      return;
    }
    last = request;
    active++;
    allocated += length;
    const abort = new AbortController();
    pending.set(request, abort);
    try {
      const deadline = AbortSignal.any([lifetime, abort.signal, AbortSignal.timeout(60000)]);
      const bytes = new Uint8Array(length);
      for (let at = start; at < end; at += chunk) {
        const part = await range(file, at, Math.min(end, at + chunk), deadline);
        bytes.set(part, at - start);
      }
      deadline.throwIfAborted();
      requireRead(!file.expired, "File version changed");
      port.postMessage({ request, bytes: bytes.buffer }, [bytes.buffer]);
    } catch (error) {
      if (!lifetime.aborted) {
        port.postMessage({ request, error: "Parquet read failed" });
      }
    } finally {
      pending.delete(request);
      active--;
      allocated -= length;
    }
  };
  return files.map(file => ({ ...file.descriptor }));
}
