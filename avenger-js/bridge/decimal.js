// Flechette exposes a signed, scaled bigint for each decimal. Keep it
// exact until the author explicitly opts into Number arithmetic.
const {abs} = Math;
const {isFinite} = Number;
const Big = BigInt;
const {String, Number: toNumber} = globalThis;
const {apply} = Reflect, exec = RegExp.prototype.exec;
const {padStart, padEnd, slice} = String.prototype;
function trimRight(text) {
    let end = text.length;
    while (end && text[end-1] === '0') end--;
    return apply(slice,text,[0,end]);
}
export function decimalText(coefficient, scale) {
    if (coefficient === null) return null;
    if (coefficient === 0n) return '0';
    const sign = coefficient < 0n ? '-' : '';
    const digits = apply(padStart,String(sign ? -coefficient : coefficient),[scale+1,'0']);
    const fraction = trimRight(apply(slice,digits,[-scale]));
    return sign + apply(slice,digits,[0,-scale]) + (fraction ? '.' + fraction : '');
}

export function parseDecimal(value, scale) {
    if (typeof value === 'number' && isFinite(value) && abs(value) < 2**53) value = String(value);
    if (typeof value !== 'string' || value.length > 512) throw Error('decimal');
    const match = apply(exec, /^([+-]?)([0-9]*)(?:\.([0-9]*))?(?:[eE]([+-]?[0-9]+))?$/, [value]);
    if (!match) throw Error('decimal');
    const sign = match[1], whole = match[2], fraction = match[3] || '';
    const exp = toNumber(match[4] || '0');
    if ((!whole && !fraction) || abs(exp) > 1024) throw Error('decimal');
    const all = whole + fraction;
    let start = 0;
    while (all[start] === '0') start++;
    const digits = apply(slice,all,[start]);
    if (!digits) return 0n;
    const significant = trimRight(digits);
    const width = digits.length + exp + scale - fraction.length;
    if (width < significant.length || width > (scale === 9 ? 38 : 76)) throw Error('decimal');
    const v = Big(apply(padEnd,significant,[width,'0']));
    return sign === '-' ? -v : v;
}
