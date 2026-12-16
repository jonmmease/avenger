CREATE FUNCTION fingerprint(s STRING) RETURNS STRING LANGUAGE js
OPTIONS (library = ['xxhash-wasm@1.1.0'])
AS r"""
  const hash = await libraries["xxhash-wasm"].default();
  const encoder = new TextEncoder();
  export default function fingerprint(text) {
    if (text === null) return null;
    return hash.h64Raw(encoder.encode(text)).toString(16).padStart(16, "0");
  }
""";

CREATE FUNCTION sha256_js(s STRING) RETURNS STRING LANGUAGE js AS FILE 'sha256.mjs';

FROM UNNEST(['abc', '', '⚽', NULL]) AS s
|> SELECT s, fingerprint(s) AS fingerprint, sha256_js(s) AS digest;
