import { test } from "node:test";
import assert from "node:assert/strict";
import { once } from "node:events";
import { serveParquet } from "../worker/parquet.mjs";

test("a port reads only bounded ranges from its pinned file", async t => {
  const { port1, port2 } = new MessageChannel();
  const lifetime = new AbortController();
  t.after(() => { lifetime.abort(); port2.close(); });
  const url = "https://example.org/sales";
  const tags = { ETag: '"sales-1"', "Content-Length": "10" };
  let status = 206;
  let count = 0;
  t.mock.method(globalThis, "fetch", async (source, options) => {
    assert.equal(source.href, url);
    assert.equal(options.credentials, "omit");
    assert.equal(options.redirect, "error");
    if (options.method === "HEAD") return new Response(null, { headers: tags });
    assert.equal(options.headers["If-Match"], tags.ETag);
    count++;
    const range = options.headers.Range.slice(6);
    const headers = { ...tags, "Content-Range": "bytes " + range + "/10", "Content-Length": "2" };
    return new Response("ab", { status, headers });
  });
  const [file] = await serveParquet([{ path: "data/sales.parquet", url }], port1, lifetime.signal);
  assert.deepEqual(file, { id: 0, path: "data/sales.parquet", size: 10 });
  let request = 0;
  async function get(start, end, id = 0) {
    port2.postMessage({ request: ++request, start, end, id });
    const [result] = await once(port2, "message");
    return result;
  }
  assert.ok((await get(0, 2, 1)).error);
  assert.ok((await get(9, 11)).error);
  assert.ok((await get(0, 1n)).error);
  assert.equal(count, 0);
  assert.equal(new TextDecoder().decode((await get(2, 4)).bytes), "ab");
  assert.equal(new TextDecoder().decode((await get(2, 4)).bytes), "ab");
  assert.equal(count, 1);
  status = 200;
  assert.ok((await get(4, 6)).error);
  status = 412;
  assert.ok((await get(4, 6)).error);
  assert.ok((await get(2, 4)).error);
  assert.equal(count, 3);
});

test("large reads split without widening the requested range and close aborts pending reads", async t => {
  const { port1, port2 } = new MessageChannel();
  const lifetime = new AbortController();
  t.after(() => { lifetime.abort(); port2.close(); });
  const size = 4 * 1024 * 1024 + 4;
  const ranges = [];
  const held = Promise.withResolvers();
  t.mock.method(globalThis, "fetch", async (_, { method, headers, signal }) => {
    const metadata = { ETag: '"v1"', "Content-Length": String(size) };
    if (method === "HEAD") return new Response(null, { headers: metadata });
    const range = headers.Range.slice(6);
    ranges.push(range);
    if (ranges.length > 2) {
      held.resolve(signal);
      await once(signal, "abort");
      throw signal.reason;
    }
    const [start, end] = range.split("-").map(Number);
    const bytes = new Uint8Array(end - start + 1);
    return new Response(bytes, {
      status: 206,
      headers: { ...metadata, "Content-Length": String(bytes.length), "Content-Range": "bytes " + range + "/" + size },
    });
  });
  await serveParquet([{ path: "data/test.parquet", url: "https://example.org/test" }], port1, lifetime.signal);
  port2.postMessage({ request: 1, id: 0, start: 1, end: size - 1 });
  const [reply] = await once(port2, "message");
  assert.equal(reply.bytes.byteLength, size - 2);
  assert.deepEqual(ranges, ["1-4194304", "4194305-4194306"]);
  port2.postMessage({ request: 2, id: 0, start: 1, end: 3 });
  const signal = await held.promise;
  lifetime.abort();
  assert.ok(signal.aborted);
});
