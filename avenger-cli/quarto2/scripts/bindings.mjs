// Bundle the web target with the same Wasm imports as the page. An opaque
// worker has no SubtleCrypto, so it must verify its bytes independently.
import { readFileSync, writeFileSync } from "node:fs";
import { Script } from "node:vm";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";
const dir = process.argv[2];
const path = join(dir, "avenger_query_web.js");
const source = readFileSync(path, "utf8");
const names = Object.keys(await import(pathToFileURL(path))).filter(name => name !== "default");
const license = readFileSync(new URL("../node_modules/@noble/hashes/LICENSE", import.meta.url), "utf8");
const result = await build({
  stdin: {
    contents: 'import { sha256 } from "@noble/hashes/sha2.js";\n' +
      'export const digest = bytes => Array.from(sha256(bytes), v => v.toString(16).padStart(2,"0")).join("");\n' + source,
    resolveDir: fileURLToPath(new URL("../", import.meta.url)),
  },
  format: "iife", globalName: "bindings", bundle: true, write: false,
  define: { "import.meta.url": "moduleURL" }, target: "es2022",
});
// Keep the bindings in one closure. The publisher takes the factory before
// the export block for the offline worker and its page. Ordinary imports
// use this entire file, including wasm-bindgen's default URL resolution.
const factory = "function createBindings(moduleURL) {\n/*! " + license + " */\n" +
  result.outputFiles[0].text + "\nreturn bindings;\n}";
if (factory.includes("import.meta") || /\bimport\s*\(/.test(factory)) throw Error("unexpected Wasm import");
new Script('"use strict";\n' + factory);
const boundary = "\n// ES module exports\n";
if (factory.includes(boundary)) throw Error("ambiguous query binding boundary");
writeFileSync(path, factory + boundary +
  "const api = createBindings(import.meta.url);\n" +
  "export default api.default;\nexport const { " + names.join(", ") + " } = api;\n");
