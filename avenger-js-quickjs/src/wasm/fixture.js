// All section and body lengths in these fixtures fit in one LEB128 byte.
const section = (id, ...data) => [id, data.length, ...data];
const header = [0,97,115,109,1,0,0,0];
const name = s => [s.length, ...Array.from(s, c => c.charCodeAt(0))];
const body = (...code) => [code.length + 2, 0, ...code, 11];
const fixture = new Uint8Array([
  ...header,
  ...section(1, 4, 96,1,127,1,127, 96,1,126,1,126, 96,1,124,1,124, 96,0,0),
  ...section(3, 6, 0,1,2,0,3,3),
  ...section(5, 1,0,1),
  ...section(6, 1,127,1,65,0,11),
  ...section(7, 9, ...name("mem"),2,0, ...name("g"),3,0,
    ...name("inc"),0,0, ...name("alias"),0,0, ...name("big"),0,1,
    ...name("num"),0,2, ...name("grow"),0,3, ...name("trap"),0,4, ...name("loop"),0,5),
  ...section(10, 6,
    ...body(32,0, 65,1, 106), // i32.add
    ...body(32,0), ...body(32,0),
    ...body(32,0, 64,0), // memory.grow
    ...body(65,0, 65,42, 58,0,0, 0), // store8 then unreachable
    ...body(3,64, 12,0, 11))
]);
function check(ok) { if (!ok) throw Error("failed check"); }
function throws(f, type) {
  try { f(); } catch (e) { if (e instanceof type) return; throw e; }
  throw Error("missing exception");
}
