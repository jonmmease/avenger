# Native structuredClone

The native JavaScript engine embeds `structured-clone.js`. It runs once in each new QuickJS context. Browser workers use their own implementation.

To rebuild after a dependency change, run these commands in this directory.

```sh
npm ci --ignore-scripts
npm run build
git diff --exit-code -- structured-clone.js
```

Review changes to the bundle and [the core-js-pure license](LICENSE) together. Cargo and the Avenger CLI use the committed file directly.
