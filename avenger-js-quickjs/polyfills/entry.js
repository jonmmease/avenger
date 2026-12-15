import structuredClone from "core-js-pure/web/structured-clone";

Object.defineProperty(globalThis, "structuredClone", {
  value: structuredClone,
  configurable: true,
  writable: true,
});
delete globalThis["__core-js_shared__"];
