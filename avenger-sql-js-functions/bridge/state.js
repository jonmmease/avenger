// Capture primitives before evaluating a guest module. State can span calls.
const {Uint8Array, DataView, Set, Date, String, Number, BigInt, Error} = globalThis;
const {apply} = Reflect;
const method = fn => (value,...args) => apply(fn,value,args);
const {isArray} = Array, arrayPrototype = Array.prototype;
const {defineProperty, getOwnPropertyDescriptor, getPrototypeOf} = Object;
const objectPrototype = Object.prototype, own = method(objectPrototype.hasOwnProperty);
const {ownKeys} = Reflect, {min,max} = Math, {asIntN} = BigInt, {isFinite} = Number;
const point = method(String.prototype.codePointAt);
const has = method(Set.prototype.has), add = method(Set.prototype.add);
const typed = getPrototypeOf(Uint8Array.prototype);
const copyTo = method(typed.set);
const tag = method(getOwnPropertyDescriptor(typed,Symbol.toStringTag).get);
const getter = name => method(getOwnPropertyDescriptor(typed,name).get);
const bufferOf = getter('buffer'), sizeOf = getter('byteLength'), offsetOf = getter('byteOffset');
const setUint32 = method(DataView.prototype.setUint32);
const setFloat64 = method(DataView.prototype.setFloat64);
const setBigInt64 = method(DataView.prototype.setBigInt64);
const getFloat64 = method(DataView.prototype.getFloat64);
const getBigInt64 = method(DataView.prototype.getBigInt64);
const getUint8 = method(DataView.prototype.getUint8);
const getUint32 = method(DataView.prototype.getUint32);

// Saved state is portable plain data, separate from SQL vectors. The host
// validates the same grammar and attaches the definition fingerprint.
const NativeDate = Date, time = Date.prototype.getTime;
const StateView = DataView, StateSet = Set;
const fromPoint = String.fromCodePoint;
const LIMIT = (1 << 20) - 40;

export function encode(state, charge) {
    let bytes = new Uint8Array(64);
    charge(64);
    let out = new StateView(bufferOf(bytes)), used = 0;
    function reserve(n) {
        const pos = used;
        used += n;
        if (used > LIMIT) throw Error('state size');
        if (used > sizeOf(bytes)) {
            const capacity = min(LIMIT, max(used, sizeOf(bytes)*2));
            charge(capacity);
            const next = new Uint8Array(capacity);
            copyTo(next,bytes);
            charge(-sizeOf(bytes));
            bytes = next;
            out = new StateView(bufferOf(bytes));
        }
        return pos;
    }
    function byte(v) { const pos = reserve(1); bytes[pos] = v; }
    function write(v, type) {
        if (v === null) return byte(0);
        if (typeof v !== type) throw Error("type");
        switch (type) {
            case "boolean": return byte(v ? 2 : 1);
            case "bigint": {
                if (asIntN(64, v) !== v) throw Error("range");
                byte(3);
                const pos = reserve(8);
                setBigInt64(out,pos, v, true);
                break;
            }
            case "number": {
                byte(4);
                const pos = reserve(8);
                setFloat64(out,pos, v, true);
                break;
            }
            case "string": {
                byte(5);
                const pos = reserve(4);
                for (let i = 0; i < v.length; i++) {
                    const c = point(v,i);
                    if (c >= 0xd800 && c <= 0xdfff) throw Error("utf16");
                    if (c < 128) { byte(c); continue; }
                    if (c < 2048) byte(192 | (c >> 6));
                    else {
                        if (c < 65536) byte(224 | (c >> 12));
                        else { i++; byte(240 | (c >> 18)); byte(128 | ((c >> 12) & 63)); }
                        byte(128 | ((c >> 6) & 63));
                    }
                    byte(128 | (c & 63));
                }
                setUint32(out,pos, used - pos - 4, true);
                break;
            }
            default: throw Error("type");
        }
    }
    function fail() { throw Error('state'); }
    function save(value, seen, depth) {
        if (depth > 64 || used > LIMIT) fail();
        if (value === null || typeof value !== "object") {
            write(value, typeof value);
            return;
        }
        if (getPrototypeOf(value) === Uint8Array.prototype) {
            if (tag(value) !== 'Uint8Array' || sizeOf(value) > LIMIT) fail();
            const view = new Uint8Array(bufferOf(value),offsetOf(value),sizeOf(value));
            byte(8);
            const pos = reserve(4+view.length);
            setUint32(out,pos,view.length,true);
            copyTo(bytes,view,pos+4);
            return;
        }
        if (getPrototypeOf(value) === NativeDate.prototype) {
            const ms = apply(time,value,[]);
            if (!isFinite(ms) || ownKeys(value).length) fail();
            byte(11);
            const pos = reserve(8);
            setBigInt64(out,pos,BigInt(ms),true);
            return;
        }
        if (has(seen,value)) fail();
        add(seen,value);
        const array = isArray(value);
        if (getPrototypeOf(value) !== (array ? arrayPrototype : objectPrototype)) fail();
        const keys = ownKeys(value);
        const count = array ? value.length : keys.length;
        if (array && (keys.length !== count + 1 || keys[count] !== "length")) fail();
        byte(array ? 6 : 7);
        const pos = reserve(4);
        setUint32(out,pos, count, true);
        for (let i = 0; i < count; i++) {
            const k = keys[i];
            if (typeof k !== "string" || (array && k !== String(i))) fail();
            const d = getOwnPropertyDescriptor(value, k);
            if (!d || !d.enumerable || !d.configurable || !d.writable ||
                !own(d, "value")) fail();
            if (!array) write(k, "string");
            save(d.value, seen, depth + 1);
        }
    }
    if (!state || typeof state !== 'object' || isArray(state)) fail();
    save(state,new StateSet(),0);
    return new Uint8Array(bufferOf(bytes),0,used);
}

export function decode(input, charge) {
    let offset = 0;
    function fail() { throw Error('state'); }
    const view = new StateView(bufferOf(input), offsetOf(input), sizeOf(input));
    const take = n => {
        if (n > sizeOf(input) - offset) fail();
        offset += n;
        return offset - n;
    };
    const u32 = () => getUint32(view,take(4), true);
    const read = () => {
        switch (getUint8(view,take(1))) {
            case 0: return null;
            case 1: return false;
            case 2: return true;
            case 3: return getBigInt64(view,take(8), true);
            case 4: return getFloat64(view,take(8), true);
            case 5: {
                const n = u32();
                if (n > sizeOf(input) - offset) throw Error("input");
                const end = offset + n;
                let s = "";
                while (offset < end) {
                    let c = input[offset++];
                    if (c > 127) {
                        const count = c < 224 ? 1 : c < 240 ? 2 : 3;
                        c &= 63 >>> count;
                        for (let j = 0; j < count; j++) c = (c << 6) | (input[offset++] & 63);
                    }
                    s += fromPoint(c);
                }
                return s;
            }
            default: throw Error("input");
        }
    };
    function restore(depth) {
        if (depth > 64) fail();
        const tag = input[offset];
        if (tag === 8) {
            offset++;
            const n = u32(), pos = take(n);
            charge(n);
            const copy = new Uint8Array(n);
            copyTo(copy,new Uint8Array(bufferOf(input),offsetOf(input)+pos,n));
            return copy;
        }
        if (tag === 11) {
            offset++;
            return new NativeDate(Number(getBigInt64(view,take(8),true)));
        }
        if (tag < 6) return read();
        if (tag !== 6 && tag !== 7) fail();
        offset++;
        const n = u32();
        if (n > sizeOf(input) - offset) fail();
        const v = tag === 6 ? [] : {};
        for (let i = 0; i < n; i++) {
            const k = tag === 6 ? String(i) : read();
            if (typeof k !== "string" || own(v, k)) fail();
            defineProperty(v, k, {__proto__:null,
                enumerable: true, configurable: true, writable: true,
                value: restore(depth + 1),
            });
        }
        return v;
    }
    if (input[0] !== 7) fail();
    const state = restore(0);
    if (offset !== sizeOf(input)) fail();
    return state;
}
