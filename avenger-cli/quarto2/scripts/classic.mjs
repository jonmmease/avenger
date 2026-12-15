// Bundle the web target with the same Wasm imports as the page. An opaque
// worker has no SubtleCrypto, so it must verify its bytes independently.
import { readFileSync, writeFileSync } from "node:fs";
import { Script } from "node:vm";
import { join } from "node:path";
import { build } from "esbuild";
const dir = process.argv[2];
const source = readFileSync(join(dir, "avenger_query_web.js"), "utf8");
const license = readFileSync(new URL("../node_modules/@noble/hashes/LICENSE", import.meta.url), "utf8");
const result = await build({
  stdin: {
    contents: 'import { sha256 } from "@noble/hashes/sha2.js";\n' +
      'export const digest = bytes => Array.from(sha256(bytes), v => v.toString(16).padStart(2,"0")).join("");\n' + source,
    resolveDir: new URL("../", import.meta.url).pathname,
  },
  format: "iife", globalName: "bindings", bundle: true, write: false,
  define: { "import.meta.url": '"about:blank"' }, target: "es2022",
});
const classic = "(function () {\n/*! " + license + " */\n" +
  result.outputFiles[0].text + "\nreturn bindings;\n})()";
if (classic.includes("import.meta") || /\bimport\s*\(/.test(classic)) throw Error("unexpected Wasm import");
new Script(classic);
writeFileSync(join(dir, "avenger-query-classic.js"), classic);
