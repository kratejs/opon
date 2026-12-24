// `switch` over ints: tables of all sizes, with holes and shared bodies, over values of every sort; and places that see many shapes.
const say = typeof print === 'function' ? print : console.log;
const hash = list => { let h = 0; for (const x of list) { const s = String(x); for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0; } return h; };
// Cases by a rule, so that every table differs: some fall through, some share a body, some are missing.
const make = (n, from, step, last) => new Function('v', `let r = 0; switch (v) { ${Array.from({ length: n }, (_, k) => { const c = `case ${from + k * step}:`; return k % 7 === 3 ? c : k % 5 === 4 ? `${c} r += ${k};` : `${c} r += ${k * 3 + 1}; break;`; }).join(' ')} ${last} } return r;`);
const odd = [undefined, null, true, false, '1', '', NaN, Infinity, -Infinity, 1.5, -0, 2 ** 31, -(2 ** 31), 2 ** 32 + 1, 5n, {}, [3], Symbol.iterator, 3.0000001];
for (const [n, from, step] of [[4, 0, 1], [5, -2, 1], [9, 10, 3], [40, 0, 1], [64, 1, 1], [65, 1, 1], [90, -20, 2], [200, 5, 1], [700, 0, 1]]) for (const last of ['', 'default: r = -1;', 'default: r = -1; break; case 9999: r = 5;']) {
  const f = make(n, from, step, last), all = [];
  for (let r = 0; r < 6; r++) for (let v = from - 3; v < from + n * step + 3; v++) all.push(f(v));
  for (let r = 0; r < 40; r++) all.push(f(from + r % 5));
  const doubles = []; for (let r = 0; r < 60; r++) { const x = new Float64Array([from + r % 9]); doubles.push(f(x[0]), f(x[0] + 0.5)); }
  const rest = []; for (let r = 0; r < 30; r++) for (const v of odd) rest.push(f(v));
  for (let v = from; v < from + n * step; v++) rest.push(f(v));
  say(n, from, step, hash(all), hash(doubles), hash(rest));
}
// In a loop, in one that a case continues or leaves, and in a function that is built in place.
const kind = k => { switch (k) { case 80: case 81: case 82: case 83: return 'a'; case 90: return 'b'; case 95: case 96: return 'c'; case 100: throw k; case 101: case 102: return 'd'; default: return 'e'; } };
let text = ''; for (let i = 0; i < 3000; i++) try { text += kind(75 + i % 30); } catch (e) { text += e; } say(hash([text]));
const loop = n => { let s = 0; out: for (let i = 0; i < n; i++) { switch (i % 11) { case 0: continue; case 1: case 2: s += 2; break; case 3: for (let k = 0; k < 3; k++) s += k; case 4: s ^= 5; break; case 5: if (i > n - 4) break out; break; case 7: s -= 1; case 8: { let q = s; s = q + 1; } break; case 10: while (s & 1) s++; } s = (s + 1) | 0; } return s; };
let sum = 0; for (let i = 0; i < 400; i++) sum = (sum * 7 + loop(i % 60)) | 0; say(sum);
const nested = (a, b) => { switch (a) { case 1: switch (b) { case 1: return 11; case 2: return 12; case 3: case 4: return 13; } case 2: return 2; case 3: return b; case 4: return -b; } return 0; };
let m = 0; for (let i = 0; i < 6000; i++) m = (m * 3 + nested(i % 6, i % 7)) | 0; say(m);
function* steps(v) { switch (v) { case 1: yield 'one'; case 2: yield 'two'; break; case 3: yield* steps(1); case 4: return 'four'; } yield 'end'; }
let g = ''; for (let i = 0; i < 500; i++) for (const x of steps(i % 6)) g += x; say(hash([g]));

// Places that see one shape, then two, then more, while the function is hot; also written to, through prototypes, and with getters.
class P { constructor(x) { this.x = x; } get twice() { return this.x * 2; } name() { return 'p' + this.x; } } class Q extends P { constructor(x) { super(x); this.y = 1; } name() { return 'q' + this.x; } }
const shapes = [i => new P(i), i => new Q(i), i => ({ x: i, name() { return 'o'; }, twice: 1 }), i => Object.assign(new P(i), { z: 1 }), i => ({ y: 0, x: i, name: () => 'f' }), i => { const o = new Q(i); delete o.y; return o; }, i => Object.create(new P(i)), i => { const o = { ['k' + i % 40]: 1, x: i }; o.name = () => 'k'; return o; }];
const use = o => { const a = o.x; o.x = a + 1; const b = o.x + (o.twice ?? 7) + (o.y ?? 0); o.last = b; return a + b + o.last + o.name().length; };
for (let known = 1; known <= shapes.length; known++) { let s = 0; for (let i = 0; i < 1500; i++) s = (s * 5 + use(shapes[(i * i + (i >> 3)) % known](i % 50))) | 0; say(known, s); }
