// Install the transfer guards before core-js captures the ArrayBuffer methods.
(() => {
  "use strict";
  const { defineProperty: define, getOwnPropertyDescriptor: descriptor, create, freeze } = Object;
  const { apply } = Reflect;
  const { TypeError, RangeError, Error, Uint8Array, ArrayBuffer } = globalThis;
  const protect = new WeakSet();
  const add = protect.add.bind(protect);
  const guarded = protect.has.bind(protect);
  const from = Array.from.bind(Array);
  const iterator = Symbol.iterator;
  const iterate = Function.call.bind(Array.prototype[iterator]);
  for (const key of ["transfer", "transferToFixedLength", "transferToImmutable"]) {
    const original = ArrayBuffer.prototype[key];
    if (original) define(ArrayBuffer.prototype, key, {
      value: function (...args) {
        if (guarded(this)) throw new TypeError("Cannot transfer WebAssembly memory");
        return apply(original, this, args);
      }
    });
  }
  return (prepare, maxBinary) => {
    const clone = structuredClone;
    globalThis.structuredClone = function (value, options) {
      const transfer = options?.transfer;
      if (transfer === undefined) return clone(value);
      if (transfer === null || (typeof transfer !== "object" && typeof transfer !== "function")) {
        throw new TypeError("Expected a transfer list");
      }
      const list = from(transfer);
      // Keep the checked list independent of later prototype changes.
      define(list, iterator, {value: () => iterate(list)});
      for (let i = 0; i < list.length; ++i) {
        if (guarded(list[i])) {
          const error = new Error("Cannot transfer WebAssembly memory");
          error.name = "DataCloneError";
          throw error;
        }
      }
      return clone(value, { transfer: list });
    };

    const get = (proto, key) => Function.call.bind(descriptor(proto, key).get);
    const length = get(ArrayBuffer.prototype, "byteLength");
    const isView = ArrayBuffer.isView;
    const view = proto => ({
      buffer: get(proto, "buffer"), offset: get(proto, "byteOffset"), length: get(proto, "byteLength")
    });
    const typed = view(Object.getPrototypeOf(Uint8Array.prototype));
    const data = view(DataView.prototype);
    const parse = JSON.parse;
    const asIntN = BigInt.asIntN;
    const round = Math.fround;
    const trunc = Math.trunc;
    const map = Function.call.bind(Array.prototype.map);

    class CompileError extends Error {}
    class LinkError extends Error {}
    class RuntimeError extends Error {}
    for (const cls of [CompileError, LinkError, RuntimeError]) {
      define(cls.prototype, "name", {value: cls.name, writable: true, configurable: true});
    }

    function bytes(input) {
      if (!isView(input)) return new Uint8Array(input, 0, length(input));
      let access = typed;
      try { typed.buffer(input); } catch { access = data; }
      const buffer = access.buffer(input);
      length(buffer); // Reject shared storage.
      return new Uint8Array(buffer, access.offset(input), access.length(input));
    }
    function convert(type, x) {
      switch (type) {
        case "i32": return x | 0;
        case "i64": return asIntN(64, x);
        case "f32": return round(x);
        case "f64": return +x;
      }
    }

    let read, isModule;
    class Module {
      #handle;
      static {
        read = m => m.#handle;
        isModule = m => m != null && (typeof m === "object" || typeof m === "function") && #handle in m;
      }
      constructor(input) {
        const source = bytes(input);
        const handle = create(null);
        if (typed.length(source) > maxBinary || !prepare(source, handle)) {
          throw new CompileError("Invalid or unsupported WebAssembly dependency");
        }
        handle.exports = parse(handle.exports);
        handle.imports = parse(handle.imports);
        this.#handle = handle;
      }
      static imports(module) {
        return map(read(module).imports, ({module, name}) => ({module, name, kind: "function"}));
      }
      static exports(module) {
        return map(read(module).exports, ({name, kind}) => ({name, kind}));
      }
    }

    const token = {};
    class Global {
      #call; #type; #mutable;
      constructor(key, call, type, mutable) {
        if (key !== token) throw new TypeError("Cannot construct WebAssembly.Global");
        this.#call = call;
        this.#type = type;
        this.#mutable = mutable;
      }
      get value() { return this.#call("get", []); }
      set value(x) {
        if (!this.#mutable) throw new TypeError("Immutable WebAssembly global");
        this.#call("set", [convert(this.#type, x)]);
      }
      valueOf() { return this.#call("get", []); }
    }
    class Memory {
      #state; #call;
      constructor(key, call, state) {
        if (key !== token) throw new TypeError("Cannot construct WebAssembly.Memory");
        this.#call = call;
        this.#state = state;
      }
      get buffer() {
        if (!this.#state.buffer) this.#call("read", []);
        return this.#state.buffer;
      }
      grow(pages) {
        const delta = trunc(+pages);
        if (!(delta >= 0 && delta <= 0xffffffff)) throw new TypeError("Invalid page count");
        return this.#call("grow", [delta]);
      }
    }
    class Instance {
      #exports;
      constructor(module, imports) {
        const handle = read(module);
        if (imports === null || (imports !== undefined && typeof imports !== "object" && typeof imports !== "function")) {
          throw new TypeError("Expected an import object");
        }
        const functions = create(null);
        for (let i = 0; i < handle.imports.length; ++i) {
          const {module: key, name} = handle.imports[i];
          const group = imports?.[key];
          if (!group || (typeof group !== "object" && typeof group !== "function")) {
            throw new TypeError("Expected a WebAssembly import namespace");
          }
          const fn = group[name];
          if (typeof fn !== "function") throw new LinkError("Expected a function import");
          functions[i] = fn;
        }
        const run = handle.instantiate();
        if (!run) throw new LinkError("Could not instantiate WebAssembly module");
        const state = create(null);
        state.invoke = (index, ...args) => apply(functions[index], undefined, args);
        state.convert = (index, x) => [convert(handle.imports[index].result, x)];
        state.install = buffer => { add(buffer); state.buffer = buffer; };
        const exports = create(null);
        const aliases = create(null);
        for (let i = 0; i < handle.exports.length; ++i) {
          const {name, kind, index, params, mutable, type} = handle.exports[i];
          const key = kind + index;
          if (!aliases[key]) {
            const call = (op, args) => {
              const result = run(state, i, op, args);
              if (result === "grow") throw new RangeError("WebAssembly memory limit");
              if (result === "trap") throw new RuntimeError("WebAssembly trapped");
              return result;
            };
            if (kind === "memory") aliases[key] = new Memory(token, call, state);
            if (kind === "global") aliases[key] = new Global(token, call, type, mutable);
            if (kind === "function") {
              const f = (...args) => {
                const converted = create(null);
                for (let k = 0; k < params.length; ++k) converted[k] = convert(params[k], k < args.length ? args[k] : undefined);
                return call("call", converted);
              };
              define(f, "length", {value: params.length});
              define(f, "name", {value: "" + index});
              aliases[key] = f;
            }
          }
          exports[name] = aliases[key];
        }
        this.#exports = freeze(exports);
      }
      get exports() { return this.#exports; }
    }
    const api = {
      Module, Instance, Memory, Global, CompileError, LinkError, RuntimeError,
      validate(input) {
        const source = bytes(input);
        return typed.length(source) <= maxBinary && prepare(source, null);
      },
      async compile(input) { return new Module(input); },
      async instantiate(input, imports) {
        if (isModule(input)) return new Instance(input, imports);
        const module = new Module(input);
        return {module, instance: new Instance(module, imports)};
      }
    };
    define(globalThis, "WebAssembly", {value: api, configurable: true, writable: true});
  };
})()
