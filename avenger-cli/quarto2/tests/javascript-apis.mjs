// Run the same three function forms in QuickJS and the published query worker.
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkDocument } from "./javascript-runtime.mjs";

const project = await mkdtemp(join(tmpdir(), "avenger-js-apis-"));
try {
  const dir = join(project, "vendor/avenger/jsdelivr");
  await mkdir(dir, { recursive: true });
  // A local fixture makes the test independent of the CDN.
  const src = 'const params = new URL("https://example.org/?n=3").searchParams; export default async function setup() { const n = Number(params.get("n")); return x => x + n; }';
  const digest = createHash("sha512").update(src).digest();
  await writeFile(join(dir, digest.toString("hex") + ".esm"), src);
  await writeFile(join(project, "avenger.toml"), "[npm]\nvendor = true\n");
  await writeFile(join(project, "avenger.lock"), `version = 0
[npm.specifiers]
sample = "sample@1.0.0"
[npm.modules."sample@1.0.0"]
size = ${Buffer.byteLength(src)}
integrity = "sha512-${digest.toString("base64")}"
`);
  await writeFile(join(project, "copy.mjs"), "export default x => structuredClone({x}).x;");
  const documentPath = join(project, "apis.av.qmd");
  await writeFile(documentPath, [
    "```{avenger-sql}",
    "DECLARE enabled BOOL DEFAULT TRUE;",
    "IMPORT MODULE avenger.controls.*;",
    "CREATE FUNCTION exact_decimal(x NUMERIC) RETURNS NUMERIC LANGUAGE js",
    'AS r"""if (x !== "7.25") throw Error("decimal"); return x;""";',
    "CREATE FUNCTION instant(t TIMESTAMP, b BYTES) RETURNS TIMESTAMP LANGUAGE js",
    'AS r"""if (b[0] !== 97 || t !== -1n) throw Error("input"); return t;""";',
    'CREATE AGGREGATE FUNCTION keep_js(x FLOAT64, d DATE, b BYTES, n BIGNUMERIC) RETURNS FLOAT64 LANGUAGE js AS r"""',
    '  const initial = await Promise.resolve({});',
    '  export function initialState() { return {...initial}; }',
    '  export function update(s, x, d, b, n) {',
    '    if (n.get(0) !== "9007199254740993") throw Error("precision");',
    '    Object.assign(s, {x: x.get(0), d: d.get(0), b: b.get(0)});',
    '  }',
    '  export function merge(s, other) { Object.assign(s, other); }',
    '  export function finalize(s) {',
    '    if (s.d !== 0 || !(s.b instanceof Uint8Array) || s.b[0] !== 97) throw Error("state");',
    '    return s.x;',
    '  }',
    '""";',
    "CREATE FUNCTION pair_js(xs FLOAT64, enabled BOOL NOT AGGREGATE) OVER w RETURNS STRUCT<xs ARRAY<FLOAT64>> LANGUAGE js",
    'AS r"""',
    '  const padding = await Promise.resolve(null);',
    '  export default (xs, enabled) => xs.toArray().map(x => ({xs: [x, padding, enabled ? 1 : 2]}));',
    '""";',
    "CREATE FUNCTION unpack(p STRUCT<xs ARRAY<FLOAT64>>, enabled BOOL) RETURNS FLOAT64 LANGUAGE js",
    'AS r"""if (p.xs[0] !== 7 || p.xs[1] !== null || p.xs[2] !== (enabled ? 1 : 2)) throw Error("nested"); return p.xs[2];""";',
    "CREATE FUNCTION copied(x FLOAT64) RETURNS FLOAT64 LANGUAGE js AS FILE 'copy.mjs';",
    "CREATE FUNCTION checked(x FLOAT64) RETURNS FLOAT64 LANGUAGE js OPTIONS(library=['sample'])",
    'AS r"""',
    '  const add = await libraries["sample"].default();',
    '  export default function check(value) {',
    '    const y = add(value);',
    '    if (y !== value + 3) throw Error("URL");',
    '    return y;',
    '  }',
    '""";',
    "CREATE FUNCTION encoded(x FLOAT64) RETURNS FLOAT64 LANGUAGE js",
    'AS r"""',
    '  const bytes = new TextEncoder().encode("⚽");',
    '  const clone = structuredClone(bytes, {transfer: [bytes.buffer]});',
    '  if (bytes.byteLength !== 0) throw Error("transfer");',
    '  const decoder = new TextDecoder();',
    '  const text = decoder.decode(clone.slice(0, 1), {stream:true}) + decoder.decode(clone.slice(1));',
    '  if (text !== "⚽") throw Error("encoding");',
    '  const ny = new Intl.DateTimeFormat("en-US", {hour:"numeric", hour12:false, timeZone:"America/New_York"});',
    '  const hour = ny.formatToParts(new Date(0)).find(p => p.type === "hour").value;',
    '  if (hour !== "19") throw Error("time zone");',
    '  if (x !== 7) throw Error("clone");',
    '  return x;',
    '""";',
    "FROM UNNEST([4.0]) AS x",
    "|> WHERE exact_decimal(NUMERIC '7.25') = NUMERIC '7.25'",
    "|> WHERE instant(TIMESTAMP '1969-12-31 23:59:59.999999+00', b'a') = TIMESTAMP '1969-12-31 23:59:59.999999+00'",
    "|> AGGREGATE keep_js(encoded(copied(checked(x))), DATE '1970-01-01', b'a', BIGNUMERIC '9007199254740993') AS x",
    "|> EXTEND pair_js(x, enabled) OVER (ORDER BY x) AS pair",
    "|> EXTEND unpack(pair, enabled) AS v",
    "|> AGGREGATE hconcat(checkbox(&enabled), mark_symbol(x => x, y => v, size => v * 20.0)) AS chart",
    "```", "",
  ].join("\n"));
  // ChangeMessage::new(ChartChange::builder().variables([VariableValue::new("enabled", false)]))
  const change = await readFile(new URL("./javascript-disabled.bin", import.meta.url));
  const chapter = (await readFile(documentPath, "utf8")).replace('Error("precision")', 'Error("chapter two")');
  await checkDocument(project, documentPath, { outputs: 1, change: Array.from(change), chapter });
} finally {
  await rm(project, { recursive: true, force: true });
}
