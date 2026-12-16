import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const { module, instance } = await WebAssembly.instantiate(readFileSync(process.argv[2]));
const sections = WebAssembly.Module.customSections(module, "avenger:function");
assert.equal(sections.length, 1);
assert.deepEqual(JSON.parse(new TextDecoder().decode(sections[0])), {
  abi: 0,
  lifetime: "single_call",
  functions: [{ name: "default", kind: "Scalar", inputs: [], output: "Float64" }],
});
const { av_alloc, av_call, memory } = instance.exports;
assert.equal(av_alloc(0), 0);
assert.equal(av_alloc(-1), 0);
assert.equal(av_call(0), 0);
const p = av_alloc(48);
assert(p && !(p % 16));
const request = new Uint32Array(memory.buffer, p, 12);
request.fill(0);
request[10] = 1;
assert.equal(av_call(p), 0);
request[10] = 0;
const reply = av_call(p);
assert(reply);
const [tag, code, data, n] = new Uint32Array(memory.buffer, reply, 8);
assert.deepEqual([tag, code, n], [3, 1, 4095]);
assert.equal(new TextDecoder().decode(new Uint8Array(memory.buffer, data, n)), "a".repeat(n));
