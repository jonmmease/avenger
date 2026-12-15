import {batchType, bool, float64, int64, utf8} from '@uwdata/flechette';

const U8 = Uint8Array, U32 = Uint32Array, I32 = Int32Array;
const F64 = Float64Array, I64 = BigInt64Array;
const {apply} = Reflect;
const {getPrototypeOf, getOwnPropertyDescriptor: descriptor, defineProperty: define} = Object;
const typed = getPrototypeOf(U8.prototype);
const bufferOf = descriptor(typed, 'buffer').get;
const sizeOf = descriptor(typed, 'byteLength').get;
const offsetOf = descriptor(typed, 'byteOffset').get;
const set = typed.set, codePoint = String.prototype.codePointAt;
const {asIntN} = BigInt;
const {ceil, max, min} = Math;
const MAX = 64 << 20;
const align = n => ceil(n / 8) * 8;
const bit = (bytes, i) => (bytes[i >> 3] >> (i & 7)) & 1;
const size = x => apply(sizeOf, x, []);
const raw = x => new U8(apply(bufferOf,x,[]), apply(offsetOf,x,[]), size(x));
function check(ok) {
    if (!ok) throw Error('invalid column');
}

function memory(input) {
    let live = size(input);
    return n => {
        live += n;
        check(n <= MAX && live <= (96 << 20));
    };
}

// Binding chooses the batch type once. Physical vectors stay private.
const types = {Boolean: bool(), Float64: float64(), Int64: int64(), String: utf8()};
const options = {useBigInt: true, useBigIntTimestamp: true, useDecimalInt: true};
function reader([name, constant]) {
    const type = types[name];
    const Batch = batchType(type, options);
    const ArrayType = name === 'Float64' ? F64 : name === 'Int64' ? I64 : U8;
    return (src, n, scalar) => {
        const {length, nullCount, validity, data, offsets} = src.node();
        check(constant ? length === 1 : length === n || (scalar && length === 1));
        check(size(data) % ArrayType.BYTES_PER_ELEMENT === 0);
        const values = new ArrayType(apply(bufferOf,data,[]), apply(offsetOf,data,[]),
            size(data) / ArrayType.BYTES_PER_ELEMENT);
        if (name === 'String') {
            check(offsets && offsets[length] === size(data));
            // No species lookup or replaceable prototype method on the private packet.
            define(values, 'subarray', {__proto__: null, value: (a,b) =>
                new U8(apply(bufferOf,data,[]), apply(offsetOf,data,[]) + a, b-a)});
        } else {
            check(!offsets && (name === 'Boolean' ? size(data) === ceil(length/8) : values.length === length));
        }
        const batch = new Batch({type, length, nullCount, validity, values, offsets});
        const get = nullCount === 0 && ArrayType !== U8 ? i => values[i] : i => batch.at(i);
        if (constant) return get(0);
        if (!scalar) return column(name,length,nullCount,validity,values,offsets,get);
        return length === 1 && n !== 1 ? () => get(0) : get;
    };
}

function packet(input, roots, reserve, scalar) {
    const buffer = apply(bufferOf,input,[]), start = apply(offsetOf,input,[]);
    const total = size(input);
    check(total >= 32 && total <= MAX && !(total % 8) && !(start % 8));
    const words = new U32(buffer,start,total/4);
    const rows = words[2];
    check(!words[0] && !words[1] && rows <= 1000000 && words[3] === roots &&
        words[4] === roots && !words[5] && words[6] === total && !words[7]);
    let cursor = 32 * (1 + roots), index = 8;
    function span() {
        const at = words[index++], n = words[index++];
        if (!n) { check(at === 0); return new U8(0); }
        check(at === cursor && at + n <= total);
        cursor = align(at + n);
        for (let j = at + n; j < cursor; j++) check(input[j] === 0);
        const view = new U8(buffer,start+at,n);
        if (scalar) return view;
        reserve(n);
        const isolated = new U8(n);
        apply(set,isolated,[view]);
        return isolated;
    }
    return {
        rows,
        node() {
            const length = words[index++], nullCount = words[index++];
            const mask = span(), off = span(), data = span();
            check(nullCount <= length && size(mask) === (nullCount ? ceil(length/8) : 0));
            const validity = nullCount ? mask : null;
            let offsets = null;
            if (size(off)) {
                check(size(off) === 4 * (length+1));
                offsets = new I32(apply(bufferOf,off,[]), apply(offsetOf,off,[]), length+1);
                check(!offsets[0]);
                for (let i=0; i<length; i++) check(offsets[i] <= offsets[i+1]);
            }
            return {length, nullCount, validity, offsets, data};
        },
        done() { check(cursor === total && index === (roots+1)*8); }
    };
}

function writer(type, n, reserve) {
    const variable = type === 'String', bits = type === 'Boolean';
    const width = bits ? ceil(n/8) : variable ? 0 : n*8;
    reserve(width + (variable ? (n+1)*4 : 0));
    let values = bits || variable ? new U8(width) : type === 'Float64' ? new F64(n) : new I64(n);
    const offsets = variable ? new I32(n+1) : null;
    let mask = null, nulls = 0, used = 0;
    function byte(c) {
        if (used === size(values)) {
            const capacity = min(MAX, max(64, used * 2));
            check(capacity > used);
            reserve(capacity);
            const next = new U8(capacity);
            apply(set, next, [values]);
            reserve(-used);
            values = next;
        }
        values[used++] = c;
    }
    function string(v) {
        check(typeof v === 'string');
        for (let i=0; i<v.length; i++) {
            const c = apply(codePoint, v, [i]);
            check(c < 0xd800 || c > 0xdfff);
            if (c < 128) { byte(c); continue; }
            if (c < 2048) byte(192 | c >> 6);
            else {
                if (c < 65536) byte(224 | c >> 12);
                else { i++; byte(240 | c >> 18); byte(128 | (c >> 12 & 63)); }
                byte(128 | (c >> 6 & 63));
            }
            byte(128 | (c & 63));
        }
    }
    function append(i, v) {
        if (v === null) {
            if (!mask) {
                reserve(ceil(n/8));
                mask = new U8(ceil(n/8));
                for (let j=0; j<i; j++) mask[j>>3] |= 1 << (j&7);
            }
            nulls++;
        } else {
            if (mask) mask[i>>3] |= 1 << (i&7);
            switch (type) {
                case 'String': string(v); break;
                case 'Boolean':
                    check(typeof v === 'boolean');
                    if (v) values[i>>3] |= 1 << (i&7);
                    break;
                case 'Float64': check(typeof v === 'number'); values[i] = v; break;
                case 'Int64':
                    check(typeof v === 'bigint' && asIntN(64,v) === v);
                    values[i] = v;
                    break;
            }
        }
        if (offsets) offsets[i+1] = used;
    }
    function finish() {
        const bytes = variable ? new U8(apply(bufferOf,values,[]),0,used) : raw(values);
        const total = 64 + (mask ? align(size(mask)) : 0) +
            (offsets ? align(size(offsets)) : 0) + align(size(bytes));
        reserve(total);
        const out = new U8(total), header = new U32(apply(bufferOf,out,[]),0,16);
        header[0] = 0x80000000;
        header[2] = header[8] = n;
        header[3] = header[4] = 1;
        header[6] = total;
        header[9] = nulls;
        let cursor = 64;
        function write(index, data) {
            if (!data || !size(data)) return;
            header[index] = cursor;
            header[index+1] = size(data);
            apply(set,out,[raw(data),cursor]);
            cursor += align(size(data));
        }
        write(10,mask); write(12,offsets); write(14,bytes);
        return out;
    }
    return {append, finish};
}

const {isInteger} = Number;
const {hasOwn} = Object;
const {ownKeys} = Reflect;
const {isArray} = Array;
const arrayPrototype = Array.prototype, objectPrototype = Object.prototype;
const bufferSize = descriptor(ArrayBuffer.prototype, 'byteLength').get;
const resizable = descriptor(ArrayBuffer.prototype, 'resizable')?.get;
const tag = descriptor(typed, Symbol.toStringTag).get;

function column(name, length, nullCount, validity, values, offsets, get) {
    function bounds(i) {
        if (!isInteger(i) || i < 0 || i >= length) throw new RangeError('column index');
    }
    const api = {
        length, nullCount, validity,
        isValid(i) { bounds(i); return !validity || !!bit(validity,i); },
        get(i) { bounds(i); return get(i); },
        *[Symbol.iterator]() { for (let i=0; i<length; i++) yield get(i); },
        toArray() { return [...this]; }
    };
    if (name === 'Boolean') return {...api, bits: values};
    if (offsets) return {...api, offsets, bytes: values};
    return {...api, values};
}

function own(obj, key) {
    const d = descriptor(obj, key);
    check(d && hasOwn(d, 'value'));
    return d.value;
}

// Accept only fixed, attached ArrayBuffer views of the exact physical type.
// ArrayBuffer.prototype.byteLength rejects SharedArrayBuffer.
function vector(v, type, n, reserve) {
    check(apply(tag,v,[]) === type.name && getPrototypeOf(v) === type.prototype &&
        size(v) === n * type.BYTES_PER_ELEMENT);
    const buffer = apply(bufferOf,v,[]);
    check(!resizable || !apply(resizable,buffer,[]));
    reserve(apply(bufferSize,buffer,[]));
    return new type(buffer,apply(offsetOf,v,[]),n);
}

function windowResult(v, type, n, reserve) {
    const out = writer(type,n,reserve);
    check(v && typeof v === 'object' && !('then' in v));
    if (isArray(v)) {
        check(getPrototypeOf(v) === arrayPrototype && v.length === n);
        for (let i=0; i<n; i++) {
            try { out.append(i,own(v,i)); }
            catch { return [2,i,'']; }
        }
    } else {
        const T = type === 'Float64' ? F64 : type === 'Int64' ? I64 : null;
        check(T);
        let validity;
        if (getPrototypeOf(v) === objectPrototype || getPrototypeOf(v) === null) {
            check(ownKeys(v).length === 2);
            validity = vector(own(v,'validity'), U8, ceil(n/8), reserve);
            v = own(v,'values');
        }
        const values = vector(v,T,n,reserve);
        for (let i=0; i<n; i++) {
            try { out.append(i,!validity || bit(validity,i) ? values[i] : null); }
            catch { return [2,i,'']; }
        }
    }
    return [0,out.finish()];
}


export function bind(signature) {
    const [kind, params, output] = JSON.parse(signature);
    const readers = params.map(reader);
    return (module, input) => {
        let row = null, status = 2;
        try {
            const reserve = memory(input);
            const scalar = kind === 'Scalar';
            const src = packet(input, readers.length, reserve, scalar);
            const n = src.rows;
            const args = [];
            for (let i=0; i<readers.length; i++) {
                define(args, i, {__proto__:null, value:readers[i](src,n,scalar)});
            }
            src.done();
            if (!scalar) {
                status = 1;
                const result = apply(module.default,undefined,args);
                status = 2;
                return windowResult(result,output,n,reserve);
            }
            const {append, finish} = writer(output,n,reserve);
            const f = module.default;
            const a = args.length > 0 && args[0], b = args.length > 1 && args[1];
            const c = args.length > 2 && args[2], d = args.length > 3 && args[3];
            const wide = {__proto__:null, length:args.length};
            for (row=0; row<n; row++) {
                status = 1;
                let v;
                switch (args.length) {
                    case 0: v = f(); break;
                    case 1: v = f(a(row)); break;
                    case 2: v = f(a(row), b(row)); break;
                    case 3: v = f(a(row), b(row), c(row)); break;
                    case 4: v = f(a(row), b(row), c(row), d(row)); break;
                    default:
                        for (let k=0; k<args.length; k++) wide[k] = args[k](row);
                        v = apply(f, undefined, wide);
                }
                status = 2;
                append(row,v);
            }
            row = null;
            return [0, finish()];
        } catch {
            return [status, row, ''];
        }
    };
}
