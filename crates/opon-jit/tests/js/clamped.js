// Doubles written to clamped arrays, and integer keys of objects that are no arrays.
const say = typeof print === 'function' ? print : console.log;
const EDGE = [0, -0, 0.5, 1.5, 2.5, 0.49999999999999994, 0.5000000000000001, 1.4999999999999998, 254.5, 254.49999999999997, 253.5, 255, 255.4, 255.5, 256, 1e9, 1e300, -1, -0.5, -0.6, -1e300, NaN, Infinity, -Infinity, 4503599627370496, 127.5, 128.5, 5e-324, 2147483648, -2147483649];
const c = new Uint8ClampedArray(64), put = (a, i, v) => { a[i & 63] = v; return a[i & 63]; };
let out = ''; for (let r = 0; r < 200; r++) { out = ''; for (let i = 0; i < EDGE.length; i++) out += put(c, i, EDGE[i]) + ','; } say('edges', out);
let sum = 0; for (let i = 0; i < 6000; i++) sum += put(c, i, i * 0.7 - 40) * (i & 7) + put(c, i, i - 100) + put(c, i, i / 2); say('mixed', sum);
{ const image = new Uint8ClampedArray(400); for (let r = 0; r < 60; r++) for (let i = 0; i < 400; i += 4) { const x = image[i] + r; image[i] = x * 1.1; image[i + 1] = x * 0.5; image[i + 2] = 300 - x * 2.3; image[i + 3] = x / 0; } let h = 0; for (const v of image) h = (h * 31 + v) | 0; say('image', h); }
{ const odd = ['12.5', true, null, undefined, { valueOf: () => 77.5 }, '', 'x']; let s = ''; for (let i = 0; i < 700; i++) { const v = i < 500 ? i / 4 : odd[i % 7]; const got = put(c, i, v); if (i > 692) s += got + ','; } let e; try { put(c, 1, 5n); } catch (x) { e = x.constructor.name; } say('others', s, e); }

const at = (o, i) => o[i], fill = (o, n, by) => { for (let i = 0; i < n; i++) o[i * by] = i; return o; }, total = (o, n, by) => { let s = 0; for (let i = 0; i < n; i++) s += o[i * by] ?? 1000; return s; };
for (const by of [1, 3, 100]) { const o = fill({}, 200, by), p = fill(Object.create(null), 200, by), q = fill(new Map, 200, by), f = fill(() => 1, 200, by); let s = 0; for (let r = 0; r < 20; r++) s += total(o, 210, by) + total(p, 210, by) + total(q, 210, by) + total(f, 200, by); say('keys', by, s); }
const objects = [{ 0: 'a', 1: 'b' }, { 0: 'c' }, Object('text'), new Uint8Array([5, 6]), [7, 8], (function () { return arguments; })(9, 10), Object.create({ 1: 'up' }), new Proxy([1, 2], { get: (t, k) => 'trap' + String(k) }), { get 0() { return 'got'; }, 1: 2 }, 'str', Object.freeze({ 0: 1, 1: 2 })];
for (const o of objects) { for (let i = 0; i < 300; i++) at(objects[0], i & 1); let s = ''; for (let i = 0; i < 40; i++) s = at(o, 0) + ':' + at(o, 1) + ':' + at(o, 2); say('at', s); }
{ const o = { 0: 1, 1: 2, 2: 3 }; let s = 0; for (let i = 0; i < 900; i++) { if (i === 500) delete o[1]; if (i === 600) Object.prototype[1] = 50; if (i === 700) Object.defineProperty(o, 2, { get: () => 100, configurable: true }); s += (at(o, 1) ?? 7) + at(o, 2); } delete Object.prototype[1]; say('changed', s); }
