import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
const bind = (0,eval)(readFileSync('bridge.js','utf8'));
const call = bind('["Scalar",[["Float64",false]],"Float64"]');
const data = new Uint8Array(96);
new Uint32Array(data.buffer).set([0,0,3,1,1,0,96,0,3,1,64,1,0,0,72,24]);
data[64] = 5;
new Float64Array(data.buffer,72).set([2,0,3]);
const identity = {default(x) { assert.equal(arguments.length,1); return x; }};
const [status, reply] = call(identity, data);
assert.equal(status,0);
const expected = data.slice();
expected[3] = 128;
assert.deepEqual(reply,expected);
for (const i of [0,24,56]) {
    const bad = data.slice();
    bad[i] ^= 1;
    assert.deepEqual(call(identity,bad),[2,null,'']);
}

// A typed-array length argument silently truncates a partial element.
const trailing = new Uint8Array(104);
trailing.set(data);
const words = new Uint32Array(trailing.buffer);
words[6] = 104;
words[15] = 25;
assert.deepEqual(call(identity,trailing),[2,null,'']);
let result;
try {
    Object.defineProperty(Array.prototype,1,{configurable:true,get(){throw Error();}});
    result = call({default:x=>x},data);
} finally {
    delete Array.prototype[1];
}
assert.deepEqual(result,[0,expected]);

// State validation must survive mutations made during the preceding callback.
const {encode,decode} = await import('./state.js');
const saved = {big: 2n, numbers:[4, null], name:'é'};
const charge = () => {};
const original = DataView.prototype.getUint32;
let restored;
try {
    DataView.prototype.getUint32 = () => { throw Error(); };
    restored = decode(encode(saved,charge),charge);
} finally {
    DataView.prototype.getUint32 = original;
}
assert.deepEqual(restored,saved);
for (const invalid of [{x:undefined},{x:1n<<64n},{get x(){return 1;}}])
    assert.throws(()=>encode(invalid,charge));

const decimal = bind('["Scalar",[],"Numeric"]');
const single = new Uint8Array(new Uint32Array([0,0,1,0,0,0,32,0]).buffer);
assert.equal(decimal({default:()=>2**53},single)[0],2);
assert.equal(decimal({default:()=>'9007199254740992'},single)[0],0);
