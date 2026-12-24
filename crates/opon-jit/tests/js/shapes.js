// Places that see objects of very many shapes share a cache: it must not mix them up, nor outlive a change.
const make = k => { const o = {}; for (let i = 0; i < k % 9; i++) o['p' + (k * 7 + i) % 23] = i; if (k % 3) o.x = k; if (k % 5 === 0) o['z' + k] = 1; return o; };
class A { get x() { return 'getter'; } } class B { } B.prototype.x = 'proto'; class C extends B { constructor() { super(); this.own = 1; } }
const others = [new A, new B, new C, [1, 2], 'text', x => x, new Map, Object.create(null), Object.create({ x: 'below' }), new Proxy({ x: 'proxy' }, {}), 5, true, Symbol('s'), 7n];
const all = [...Array.from({ length: 60 }, (_, k) => make(k)), ...others];
const read = o => o.x, size = o => o.length, own = o => o.own, name = o => o.name;
const show = v => typeof v === 'symbol' ? 'sym' : String(v);
function round(f) { let s = ''; for (const o of all) s += show(f(o)) + ','; return s; }
let last = {};
function check(when) { for (const f of [read, size, own, name]) { let r; for (let i = 0; i < 6; i++) r = round(f); if (last[f] !== r) print(when, r); last[f] = r; } }
check('start');
B.prototype.x = 'changed'; check('value');
delete B.prototype.x; check('deleted');
Object.prototype.x = 'everywhere'; check('object'); delete Object.prototype.x; check('gone');
Object.defineProperty(B.prototype, 'x', { get() { return 'g' + (this.own ?? 0); }, configurable: true }); check('accessor');
String.prototype.x = 'on strings'; check('string'); delete String.prototype.x;
for (let k = 0; k < 60; k += 4) { all[k].x = 'new' + k; delete all[k + 1].x; } check('written');
for (let k = 0; k < 60; k += 7) Object.setPrototypeOf(all[k], { x: 'under' + k, own: k }); check('prototypes');
for (let i = 0; i < 3000; i++) make(i * 31); check('garbage');
for (let k = 0; k < 60; k++) for (let i = 0; i < (k === 9 ? 600 : 2); i++) all[k]['more' + i + '_' + k] = i; check('large');
delete all[9].more5_9; all[9].x = 'big'; check('dictionary'); delete all[9].x; check('dictionary again');

// Strings find their prototype without a shape that names it: caches have to notice all the same when it changes.
function late(s) { return s.newProp; } function trims(s) { return s.trim; }
{ const r = []; for (let i = 0; i < 40; i++) r[0] = late('a'); String.prototype.newProp = 1; for (let i = 0; i < 40; i++) r[1] = late('a'); delete String.prototype.newProp; r[2] = late('a'); print(r.map(String).join()); }
{ const r = [], old = String.prototype.trim; for (let i = 0; i < 40; i++) trims('a'); delete String.prototype.trim; r.push(trims('a')); Object.prototype.trim = 5; r.push(trims('a')); delete Object.prototype.trim; String.prototype.trim = old; r.push(trims('a') === old); print(r.map(String).join()); }
{ const at = i => 'abc'[i]; let r = []; for (let i = 0; i < 40; i++) r[0] = [at(1), at(5), [1, , 3][1], Object('xy')[1]].map(String).join(); String.prototype[5] = 'five'; r[1] = [at(1), at(5), Object('xy')[5]].join(); delete String.prototype[5]; r[2] = String(at(5)); print(r.join(' ')); }
