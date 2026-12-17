import {decimalText, parseDecimal} from './decimal.js';
import {encode,decode} from './state.js';
import {binary, dateDay, timestamp, TimeUnit, decimal128, decimal256, bool, float64, int64, utf8} from '@uwdata/flechette';
import {
    BinaryBatch, BoolBatch, DateDayBatch, DecimalBigIntBatch, DirectBatch, Utf8Batch
} from '@uwdata/flechette/src/batch.js';

const View = DataView, get32 = View.prototype.getUint32;
const U8 = Uint8Array, U32 = Uint32Array, I32 = Int32Array;
const F64 = Float64Array, I64 = BigInt64Array;
const {apply} = Reflect;
const {freeze} = Object;
const exec = RegExp.prototype.exec;
const {getPrototypeOf, getOwnPropertyDescriptor: descriptor, defineProperty: define} = Object;
const typed = getPrototypeOf(U8.prototype);
const bufferOf = descriptor(typed, 'buffer').get;
const sizeOf = descriptor(typed, 'byteLength').get;
const offsetOf = descriptor(typed, 'byteOffset').get;
const set = typed.set, codePoint = String.prototype.codePointAt;
const {asIntN} = BigInt, integer = BigInt, {isSafeInteger} = Number;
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
const Wide = BigUint64Array;
// Select the same readers as Flechette's batchType with useBigInt,
// useBigIntTimestamp and useDecimalInt, without importing every Arrow reader.
const types = {
    Bytes: {type: binary(), Batch: BinaryBatch},
    Date: {type: dateDay(), Batch: DateDayBatch},
    Timestamp: {type: timestamp(TimeUnit.MICROSECOND,'UTC'), Batch: DirectBatch},
    Numeric: {type: decimal128(38,9), Batch: DecimalBigIntBatch},
    BigNumeric: {type: decimal256(76,38), Batch: DecimalBigIntBatch},
    Boolean: {type: bool(), Batch: BoolBatch},
    Float64: {type: float64(), Batch: DirectBatch},
    Int64: {type: int64(), Batch: DirectBatch},
    String: {type: utf8(), Batch: Utf8Batch}
};

// Lists and structs use the child batch readers but materialize a fresh
// logical value on every access. Constants follow the scalar path.
function nestedReader(type, constant) {
    const list = hasOwn(type, 'Array');
    const fields = list ? [['child',type.Array]] : type.Struct;
    const readers = fields.map(field => reader([field[1],false]));
    return (src,n,scalar) => {
        const {length, nullCount, validity, offsets, data} = src.node();
        check((constant ? length === 1 : length === n || (scalar && length === 1)) &&
            !size(data) && !!offsets === list);
        const privateRead = scalar || constant;
        const children = {__proto__:null}, getters = {__proto__:null};
        for (let j=0; j<fields.length; j++) {
            const child = readers[j](src,list ? offsets[length] : length,privateRead);
            children[fields[j][0]] = child;
            getters[j] = privateRead ? child : child.get;
        }
        function get(i) {
            if (validity && !bit(validity,i)) return null;
            const value = list ? [] : {};
            const start = list ? offsets[i] : 0;
            const count = list ? offsets[i+1]-start : fields.length;
            for (let j=0; j<count; j++) {
                const cell = list ? getters[0](start+j) : getters[j](i);
                define(value,list ? j : fields[j][0], {__proto__:null,
                    enumerable:true, configurable:true, writable:true, value:cell});
            }
            return value;
        }
        if (constant) return src.kind === 'Aggregate' ? () => get(0) : get(0);
        if (scalar) return length === 1 ? () => get(0) : get;
        const base = column(type,length,nullCount,validity,null,null,get);
        return list ? {...base, offsets, child:children.child} : {...base, fields:children};
    };
}

function nodeCount(type) {
    if (typeof type === 'string') return 1;
    if (hasOwn(type,'Array')) return 1+nodeCount(type.Array);
    let count = 1;
    for (let i=0; i<type.Struct.length; i++) count += nodeCount(type.Struct[i][1]);
    return count;
}


function reader([name, constant]) {
    if (typeof name === 'object') return nestedReader(name,constant);
    const {type, Batch} = types[name];
    const scale = name === 'Numeric' ? 9 : name === 'BigNumeric' ? 38 : 0;
    const words = scale === 9 ? 2 : scale === 38 ? 4 : 1;
    const ArrayType = name === 'Date' ? I32 : name === 'Timestamp' ? I64 : scale ? Wide : name === 'Float64' ? F64 : name === 'Int64' ? I64 : U8;
    return (src, n, scalar) => {
        const {length, nullCount, validity, data, offsets} = src.node();
        check(constant ? length === 1 : length === n || (scalar && length === 1));
        check(size(data) % ArrayType.BYTES_PER_ELEMENT === 0);
        const values = new ArrayType(apply(bufferOf,data,[]), apply(offsetOf,data,[]),
            size(data) / ArrayType.BYTES_PER_ELEMENT);
        if (name === 'String' || name === 'Bytes') {
            check(offsets && offsets[length] === size(data));
            // No species lookup or replaceable prototype method on the private packet.
            define(values, 'subarray', {__proto__: null, value: (a,b) =>
                new U8(apply(bufferOf,data,[]), apply(offsetOf,data,[]) + a, b-a)});
        } else {
            check(!offsets && (name === 'Boolean' ? size(data) === ceil(length/8) : values.length === length*words));
        }
        const batch = new Batch({type, length, nullCount, validity, values, offsets});
        if (scale) {
            const get = i => decimalText(batch.at(i),scale);
            if (constant) return src.kind === 'Aggregate' ? () => get(0) : get(0);
            if (scalar) return length === 1 ? () => get(0) : get;
            const base = column(name,length,nullCount,validity,null,null,get);
            return {...base, scale, precision: scale === 9 ? 38 : 76,
                coefficient(i) { return base.isValid(i) ? batch.at(i) : null; }};
        }
        if (name === 'Bytes') {
            const get = i => {
                const view = batch.at(i);
                if (view === null) return null;
                const copy = new U8(size(view));
                apply(set,copy,[view]);
                return copy;
            };
            if (constant) return src.kind === 'Aggregate' ? () => get(0) : get(0);
            if (scalar) return length === 1 ? () => get(0) : get;
            return column(name,length,nullCount,validity,values,offsets,get);
        }
        const get = name === 'Date' ? i => !validity || bit(validity,i) ? values[i] : null :
            nullCount === 0 && ArrayType !== U8 ? i => values[i] : i => batch.at(i);
        if (constant) return src.kind === 'Aggregate' ? () => get(0) : get(0);
        if (!scalar) return column(name,length,nullCount,validity,values,offsets,get);
        return length === 1 && n !== 1 ? () => get(0) : get;
    };
}

function packet(input, readers, reserve, kind, varying, counts) {
    const buffer = apply(bufferOf,input,[]), start = apply(offsetOf,input,[]);
    const total = size(input);
    check(total >= 32 && total <= MAX && !(total % 8) && !(start % 8));
    const words = new U32(buffer,start,total/4);
    const rows = words[2];
    const phase = words[0], scalar = kind === 'Scalar';
    check(kind === 'Aggregate' ? phase >= 1 && phase <= 4 : phase === (kind === 'Table' ? 5 : 0));
    const first = phase === 0 || phase === 2 || phase === 5 ? 0 : varying;
    const roots = readers.length - first;
    const nodes = first ? counts.options : counts.all;
    check(!words[1] && rows <= 1000000 && words[3] === roots &&
        words[4] === nodes && words[6] === total && !words[7]);
    let cursor = 32 * (1 + nodes), index = 8;
    const states = [];
    const end = cursor + words[5];
    check(end <= total && end % 8 === 0);
    if (words[5]) {
        check(phase > 1 && phase < 5);
        const state = new View(buffer,start+cursor,words[5]);
        const count = apply(get32,state,[0,true]);
        let pos = 4;
        check(count && count <= rows+1);
        for (let j=0; j<count; j++) {
            const length = apply(get32,state,[pos,true]);
            pos += 4;
            check(length && pos+length <= words[5]);
            define(states,j,{__proto__:null,value:new U8(buffer,start+cursor+pos,length)});
            pos += length;
        }
        check(align(pos) === words[5]);
        for (; pos<words[5]; pos++) check(!input[cursor+pos]);
        cursor = end;
    }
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
        rows, phase, states, first, varying, kind,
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
        done() { check(cursor === total && index === (nodes+1)*8); }
    };
}

// A builder owns the normalized buffers for one node. Variable-length
// list children grow as cells arrive, so a scalar may reuse a result object.
function writer(type,n,reserve,phase = 0,trace = {}) {
    const nodes = [];
    let left = 1000000;
    function descend(index,fn,i,value,key) {
        const parent = trace.path;
        trace.path = parent ? parent+'/'+index : String(index);
        fn(i,key === null ? null : own(value,key));
        trace.path = parent;
    }
    function builder(type,capacity) {
        const list = typeof type === 'object' && hasOwn(type,'Array');
        const fields = typeof type === 'object' && !list ? type.Struct : null;
        const variable = type === 'String' || type === 'Bytes';
        const bits = type === 'Boolean';
        const scale = type === 'Numeric' ? 9 : type === 'BigNumeric' ? 38 : 0;
        const words = scale === 9 ? 2 : scale === 38 ? 4 : 1;
        const T = scale ? Wide : type === 'Date' ? I32 : type === 'Float64' ? F64 : I64;
        let mask = null, nulls = 0, used = 0, count = 0;
        let values = new U8(0), offsets = null;
        function grow(old,T,len) {
            reserve(len*T.BYTES_PER_ELEMENT);
            const next = new T(len);
            if (old && size(old)) {
                apply(set,next,[old]);
                reserve(-size(old));
            }
            return next;
        }
        function allocate(length) {
            if (list || variable) offsets = grow(offsets,I32,length+1);
            else if (bits) values = grow(values,U8,ceil(length/8));
            else if (!fields) values = grow(values,T,length*words);
            if (mask) mask = grow(mask,U8,ceil(length/8));
            capacity = length;
        }
        allocate(capacity);
        define(nodes,nodes.length,{__proto__:null,value:spans});
        const child = list ? builder(type.Array,0) : null;
        const columns = {__proto__:null};
        if (fields) {
            check(capacity*fields.length <= left);
            for (let j=0; j<fields.length; j++) columns[j] = builder(fields[j][1],capacity);
        }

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
            if (i === capacity) allocate(max(8,capacity*2));
            count++;
            if (v === null) {
                if (!mask) {
                    mask = grow(null,U8,ceil(capacity/8));
                    for (let j=0; j<i; j++) mask[j>>3] |= 1 << (j&7);
                }
                nulls++;
            } else if (mask) mask[i>>3] |= 1 << (i&7);
            if (list || fields) {
                if (v !== null) {
                    check(v && typeof v === 'object' && !('then' in v));
                    const proto = getPrototypeOf(v);
                    if (list) check(isArray(v) && proto === arrayPrototype);
                    else check((proto === objectPrototype || proto === null) && ownKeys(v).length === fields.length);
                }
                const length = list ? (v === null ? 0 : own(v,'length')) : fields.length;
                check(isInteger(length) && length >= 0 && length <= left);
                left -= length;
                for (let j=0; j<length; j++) {
                    if (list) descend(j,child,used++,v,j);
                    else descend(j,columns[j],i,v,v === null ? null : fields[j][0]);
                }
            } else if (v !== null) {
                switch (type) {
                    case 'Numeric':
                    case 'BigNumeric': {
                        let vScaled = parseDecimal(v,scale);
                        for (let j=0; j<words; j++) {
                            values[i*words+j] = vScaled;
                            vScaled >>= 64n;
                        }
                        break;
                    }
                    case 'Bytes': {
                        const length = size(v);
                        check(length <= MAX-used);
                        const bytes = vector(v,U8,length, () => {});
                        for (let j=0; j<length; j++) byte(bytes[j]);
                        break;
                    }
                    case 'Date':
                        check(isInteger(v) && v >= -719162 && v <= 2932896);
                        values[i] = v;
                        break;
                    case 'Timestamp':
                        check(typeof v === 'bigint' && v >= -62135596800000000n && v < 253402300800000000n);
                        values[i] = v;
                        break;
                    case 'String': string(v); break;
                    case 'Boolean':
                        check(typeof v === 'boolean');
                        if (v) values[i>>3] |= 1 << (i&7);
                        break;
                    case 'Float64': check(typeof v === 'number'); values[i] = v; break;
                    case 'Int64':
                        if (isSafeInteger(v) || (typeof v === 'string' && v.length <= 20 && apply(exec, /^[+-]?[0-9]+$/, [v]))) {
                            v = integer(v);
                        }
                        check(typeof v === 'bigint' && asIntN(64,v) === v);
                        values[i] = v;
                        break;
                }
            }
            if (offsets) offsets[i+1] = used;
        }
        function spans() {
            const length = variable ? used : list || fields ? 0 :
                bits ? ceil(count/8) : count*words*T.BYTES_PER_ELEMENT;
            const bytes = (v,n) => new U8(apply(bufferOf,v,[]),0,n);
            return {count,nulls,buffers:[mask && bytes(mask,ceil(count/8)),
                offsets && bytes(offsets,4*(count+1)),bytes(values,length)]};
        }
        return append;
    }
    const append = builder(type,n);
    function finish() {
        let total = 32*(1+nodes.length);
        for (let i=0; i<nodes.length; i++) {
            const {buffers} = nodes[i]();
            for (let j=0; j<3; j++) if (buffers[j]) total += align(size(buffers[j]));
        }
        reserve(total);
        const out = new U8(total), header = new U32(apply(bufferOf,out,[]),0,8*(1+nodes.length));
        header[0] = 0x80000000+phase;
        header[2] = n;
        header[3] = 1;
        header[4] = nodes.length;
        header[6] = total;
        let cursor = size(header);
        for (let i=0; i<nodes.length; i++) {
            const {count,nulls,buffers} = nodes[i]();
            const base = 8*(i+1);
            header[base] = count;
            header[base+1] = nulls;
            for (let j=0; j<3; j++) {
                const data = buffers[j];
                if (!data || !size(data)) continue;
                header[base+2+j*2] = cursor;
                header[base+3+j*2] = size(data);
                apply(set,out,[data,cursor]);
                cursor += align(size(data));
            }
        }
        return out;
    }
    return {append,finish};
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
    if (!values) return api;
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
    const trace = {path: ""};
    const out = writer(type,n,reserve,0,trace);
    check(v && typeof v === 'object' && !('then' in v));
    if (isArray(v)) {
        check(getPrototypeOf(v) === arrayPrototype && v.length === n);
        for (let i=0; i<n; i++) {
            try { out.append(i,own(v,i)); }
            catch { return [2,i,trace.path]; }
        }
    } else {
        const T = type === 'Float64' ? F64 : type === 'Int64' || type === 'Timestamp' ? I64 : type === 'Date' ? I32 : null;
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
            catch { return [2,i,trace.path]; }
        }
    }
    return [0,out.finish()];
}


function aggregate(module, src, args, output, reserve) {
    const {initialState, update, merge, finalize} = module;
    const {phase, states, rows} = src;
    const fresh = states.length === (phase === 3 ? rows : 0);
    let status = 3, row = null;
    const trace = {path: ""};
    // Avoid slice/species and iterators on guest-modifiable prototypes.
    function argumentsFor(tail, start, ...prefix) {
        for (let i=start; i<tail.length; i++)
            define(prefix, prefix.length, {__proto__:null, value:typeof tail[i] === 'function' ? tail[i]() : tail[i]});
        return prefix;
    }
    // Materialize mutable constant cells afresh for each callback.
    const start = phase === 2 ? src.varying : 0;
    try {
        check(fresh || states.length === (phase === 3 ? rows+1 : 1));
        let state;
        if (fresh) {
            status = 1;
            state = apply(initialState, undefined, argumentsFor(args,start));
            status = 3;
            if (phase !== 1) encode(state,reserve);
        } else state = decode(states[0],reserve);
        if (phase === 2) {
            status = 1;
            const result = apply(update,undefined,argumentsFor(args,0,state));
            status = 3;
            check(result === undefined);
        } else if (phase === 3) {
            for (row=0; row<rows; row++) {
                const partial = decode(states[row + (fresh ? 0 : 1)],reserve);
                status = 1;
                const result = apply(merge,undefined,argumentsFor(args,start,state,partial));
                status = 3;
                check(result === undefined);
            }
            row = null;
        } else if (phase === 4) {
            status = 1;
            const result = apply(finalize,undefined,argumentsFor(args,start,state));
            status = 2;
            const out = writer(output,1,reserve,phase,trace);
            out.append(0,result);
            return [0,out.finish()];
        }
        const saved = encode(state,reserve);
        const total = 40 + align(size(saved));
        reserve(total);
        const reply = new U8(total);
        const words = new U32(apply(bufferOf,reply,[]));
        words[0] = 0x80000000 + phase;
        words[5] = total-32;
        words[6] = total;
        words[8] = 1;
        words[9] = size(saved);
        apply(set,reply,[saved,40]);
        return [0,reply];
    } catch {
        return [status,row,trace.path];
    }
}


// The map is a separate u32 lane. Added fields use the window column
// representation so nested values and nulls have one set of checks.
function tableResult(v, fields, gather, rows, reserve) {
    check(v && typeof v === 'object' && !('then' in v));
    check(ownKeys(v).length === (gather ? 1 : 0) + (fields.length ? 1 : 0));
    const columns = fields.length ? own(v,'columns') : null;
    if (fields.length) check(columns && typeof columns === 'object' && ownKeys(columns).length === fields.length);
    const first = gather ? own(v,'sourceRows') : own(columns,fields[0][0]);
    const view = !isArray(first) && !gather &&
        (getPrototypeOf(first) === objectPrototype || getPrototypeOf(first) === null);
    const source = view ? own(first,'values') : first;
    const n = source.length;
    check(isInteger(n) && n >= 0 && n <= 1000000);
    let map;
    if (gather) {
        reserve(4*n);
        map = new U32(n);
        const array = isArray(first);
        if (array) check(getPrototypeOf(first) === arrayPrototype);
        const typed = array ? null : vector(first,U32,n,reserve);
        for (let i=0; i<n; i++) {
            const index = array ? own(first,i) : typed[i];
            check(isInteger(index) && index >= 0 && index < rows);
            map[i] = index;
        }
    }
    const header = align(24+4*fields.length);
    let total = header + (gather ? align(4*n) : 0);
    const buffers = [];
    for (let i=0; i<fields.length; i++) {
        const result = windowResult(own(columns,fields[i][0]),fields[i][1],n,reserve);
        if (result[0]) return result;
        define(buffers,i,{__proto__:null,value:result[1]});
        total += size(result[1]);
    }
    reserve(total);
    const bytes = new U8(total), words = new U32(apply(bufferOf,bytes,[]));
    words[0] = 0x80000005;
    words[1] = gather ? 1 : 0;
    words[2] = n;
    words[3] = fields.length;
    words[4] = total;
    if (map) apply(set,bytes,[raw(map),header]);
    let cursor = header + (gather ? align(4*n) : 0);
    for (let i=0; i<buffers.length; i++) {
        words[6+i] = size(buffers[i]);
        apply(set,bytes,[buffers[i],cursor]);
        cursor += size(buffers[i]);
    }
    return [0,bytes];
}

export function bind(signature) {
    const [kind, params, output, roles, gather] = JSON.parse(signature);
    const counts = {all:0, options:0};
    for (const [type,constant] of params) {
        const nodes = nodeCount(type);
        counts.all += nodes;
        if (constant) counts.options += nodes;
    }
    const readers = params.map(reader);
    const varying = params.filter(p => !p[1]).length;
    return (module, input) => {
        let row = null, status = 2;
        const trace = {path: ""};
        try {
            const reserve = memory(input);
            const scalar = kind === 'Scalar';
            const src = packet(input, readers, reserve, kind, varying, counts);
            const n = src.rows;
            const args = [];
            for (let i=src.first; i<readers.length; i++) {
                define(args, i-src.first, {__proto__:null, value:readers[i](src,n,scalar)});
            }
            src.done();
            if (kind === 'Table') {
                const grouped = [];
                let next = 0;
                for (let i=0; i<roles.length; i++) {
                    const role = roles[i];
                    let v;
                    if (role === 'Rows') v = freeze({rows:n});
                    else if (hasOwn(role,'Columns')) {
                        v = [];
                        for (let j=0; j<role.Columns.length; j++) {
                            define(v,j,{__proto__:null,value:args[next++],enumerable:true});
                        }
                        freeze(v);
                    } else v = args[next++];
                    define(grouped,i,{__proto__:null,value:v});
                }
                check(next === args.length);
                status = 1;
                const result = apply(module.default,undefined,grouped);
                status = 2;
                return tableResult(result, output, gather, n, reserve);
            }
            if (kind === 'Aggregate') return aggregate(module,src,args,output,reserve);
            if (!scalar) {
                status = 1;
                const result = apply(module.default,undefined,args);
                status = 2;
                return windowResult(result,output,n,reserve);
            }
            const {append, finish} = writer(output,n,reserve,0,trace);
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
            return [status, row, trace.path];
        }
    };
}
