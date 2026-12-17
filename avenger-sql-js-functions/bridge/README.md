# JavaScript function bridge

Run `npm ci --ignore-scripts`, `npm run build`, and `node test.mjs` here. Commit bridge.js and LICENSES.txt with any changes. Verify with `git diff --exit-code -- .`. Rust embeds the expression directly. No npm installation is required to build Avenger or run a function.

The bridge imports the batch classes from the pinned Flechette package’s `src/batch.js`. When upgrading Flechette, check the reader choices in `index.js` against its `batchType` and verify that `@uwdata/wk-geojson` still has no required initialization. The build checks that no GeoJSON code ships in the bundle.

The signature determines the physical type of each node. The 32-byte header stores eight little-endian u32 words for phase, reserved flags, row count, root count, node count, state bytes, total bytes and a reserved zero. A reply sets the phase high bit. Each 32-byte node holds length, null count, then offset and size for validity, offsets and values. Offsets are absolute. An absent span has both words zero. Present spans are packed in order and padded to eight bytes with zeros. See packet.rs for the Rust implementation.

Table requests use phase 5. The bound layout expands each column list into roots and encodes each scalar once. The table argument contributes the input row count and no root.

The reply begins with six little-endian u32 words for the phase with its high bit set, map presence, output row count, field count, total length and zero. One u32 length per field follows. After alignment to eight bytes, an optional array of u32 source row indices precedes the field packets. Align the array to eight bytes. Each field packet is a complete single-column reply in declaration order, including optional fields that SQL omits.
