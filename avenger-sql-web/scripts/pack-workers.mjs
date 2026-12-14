// Assemble a version-matched classic worker and ES module client.
import { createHash } from "node:crypto";
import { readFile, writeFile, copyFile, mkdir } from "node:fs/promises";
import { join } from "node:path";

const [, , source, out] = process.argv;
const file = name => new URL("../worker/" + name, import.meta.url);
await mkdir(out, { recursive: true });
const glue = await readFile(join(source, "avenger_sql_web.js"), "utf8");
if (!glue.includes("let wasm_bindgen =")) throw Error("Build avenger-sql-web with --target no-modules");
const script = glue + "\n" + await readFile(file("worker.js"), "utf8");
const wasm = await readFile(join(source, "avenger_sql_web_bg.wasm"));
const hash = bytes => Array.from(createHash("sha256").update(bytes).digest());
const digests = JSON.stringify({ script: hash(script), wasm: hash(wasm) });
const session = await readFile(file("session.mjs"), "utf8");
await writeFile(join(out, "sql-worker.js"), script);
await writeFile(join(out, "avenger_sql_web_bg.wasm"), wasm);
await writeFile(join(out, "session.mjs"), session.replace("/* ASSET_DIGESTS */ null", digests));
await copyFile(file("client.mjs"), join(out, "client.mjs"));
