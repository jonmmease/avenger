// Exercise the same offline package through native rendering and a live worker.
import { cp, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { checkDocument, repo } from "./javascript-runtime.mjs";

const project = await mkdtemp(join(tmpdir(), "avenger-js-wasm-"));
try {
  await cp(join(repo, "examples/js-wasm-hashes"), project, { recursive:true,
    filter: path => !path.endsWith("node_modules") });
  const definitions = (await readFile(join(project, "hashes.av.sql"), "utf8")).split("FROM UNNEST")[0];
  const path = join(project, "hashes.av.qmd");
  await writeFile(path, [
    "```{avenger-sql}",
    "DECLARE enabled BOOL DEFAULT TRUE;",
    "IMPORT MODULE avenger.controls.*;",
    definitions,
    'CREATE FUNCTION verify_hashes(x STRING, y STRING, on_off BOOL) RETURNS FLOAT64 LANGUAGE js AS r"""',
    '  if (x !== (on_off ? "44bc2cf5ad770999" : "ef46db3751d8e999") ||',
    '      !y.startsWith(on_off ? "ba7816bf" : "e3b0c44298fc1c14")) throw Error("wrong digest");',
    '  return on_off ? 2 : 1;',
    '""";',
    "FROM UNNEST(['abc']) AS s",
    "|> EXTEND IF(enabled, s, '') AS input_text",
    "|> EXTEND verify_hashes(fingerprint(input_text), sha256_js(input_text), enabled) AS n",
    "|> AGGREGATE hconcat(checkbox(&enabled), mark_symbol(x => n, y => n, size => n * 20.0)) AS chart",
    "```", "",
  ].join("\n"));
  const change = await readFile(new URL("./javascript-disabled.bin", import.meta.url));
  await checkDocument(project, path, { outputs:1, change:Array.from(change), tamper:true, wasm:true });
} finally {
  await rm(project, { recursive:true, force:true });
}
