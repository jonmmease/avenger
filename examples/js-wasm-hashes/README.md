# Fingerprint strings with two WebAssembly packages

Run the example from this directory with the default Avenger CLI build.

```sh
avenger query --allow-js --allow-wasm --locked --offline -f hashes.av.sql
```

For `abc`, the xxHash64 result is `44bc2cf5ad770999`. The SHA-256 result starts with `ba7816bf`. Both functions preserve SQL nulls.

The inline function loads the pinned `xxhash-wasm` module from the vendor directory. To refresh that directory from the project lock, run `avenger vendor`. The second function loads a self-contained ES module. To rebuild it from `sha256.js`, run the following commands in this directory.

```sh
npm ci --ignore-scripts
npm run build
```

Both packages embed their Wasm bytes. Module setup can await the package factory. Each SQL call then computes its result synchronously. The SHA-256 function resets its hasher before each input. An engine can initialize either module again after eviction.

The vendor directory contains the jsDelivr build of xxhash-wasm 1.1.0. See `xxhash-LICENSE`. The generated `sha256.mjs` includes hash-wasm 4.12.0. See `hash-wasm-LICENSE`.
