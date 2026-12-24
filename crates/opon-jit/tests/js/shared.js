// The table of property places that all code shares: names, computed keys, private names, writes that add, and changes
// that must be noticed. Places here see far more shapes than a cache of their own holds.
const shapes = 24, made = [];
for (let i = 0; i < shapes; i++) { const o = i % 5 === 4 ? Object.create({ up: 'p' + i, kind: -1 }) : {}; for (let k = 0; k < i % 11; k++) o['f' + (i * 3 + k) % 17] = k; o.kind = i; o.flag = i & 1; made.push(o); }
const sumKinds = () => { let s = 0; for (const o of made) s += o.kind * 2 + o.flag; return s; };
const setFlags = v => { for (const o of made) o.flag = v; };
const ups = () => made.map(o => o.up).join();
for (let i = 0; i < 60; i++) { setFlags(i); sumKinds(); ups(); }
print(sumKinds(), ups());
const addTo = (o, v) => { o.added = v; return o; };
{ let s = 0; for (let i = 0; i < 400; i++) { const o = {}; for (let k = 0; k < i % 13; k++) o['g' + k] = k; addTo(o, i); s += o.added + Object.keys(o).length; } print(s); }
// A setter that turns up on a prototype after additions were cached, and one that a definition does not see.
class Base { } class Many extends Base { constructor(n) { super(); for (let k = 0; k < n; k++) this['m' + k] = k; } }
{ let r = []; for (let i = 0; i < 60; i++) addTo(new Many(i % 12), i); Object.defineProperty(Base.prototype, 'added', { set(v) { r.push(v); }, configurable: true }); for (let i = 0; i < 12; i++) { const o = addTo(new Many(i), 'set' + i); r.push(Object.hasOwn(o, 'added')); } delete Base.prototype.added; r.push(Object.hasOwn(addTo(new Many(3), 1), 'added')); print(r.join()); }
{ let r = 0; for (let i = 0; i < 40; i++) { const p = { set v(x) { r++; } }; const a = { __proto__: p, ['q' + i % 9]: 1, v: 5 }; const b = { __proto__: p, ['q' + i % 9]: 1 }; b.v = 5; r += Object.hasOwn(a, 'v') * 100 + Object.hasOwn(b, 'v') * 10000; } print(r); }
// Read-only and frozen.
{ const all = []; for (let i = 0; i < 30; i++) { const o = { ['z' + i % 10]: 1, w: i }; if (i % 3 === 1) Object.freeze(o); if (i % 3 === 2) Object.defineProperty(o, 'w', { writable: false }); all.push(o); } const put = (o, v) => { o.w = v; }; for (let n = 0; n < 20; n++) for (const o of all) put(o, 'w' + n); print(all.map(o => o.w).join()); const strict = (o, v) => { 'use strict'; o.w = v; }; let bad = 0; for (const o of all) try { strict(o, 1); } catch (e) { bad += e instanceof TypeError; } print(bad); }
// Computed keys: names made at run time, symbols, indexes in strings, and what is no name.
const sym = Symbol('s'), keyed = made.map((o, i) => { const c = { ...o }; c[sym] = i * 2; c['12'] = 'twelve'; return c; });
const pick = (o, k) => o[k], give = (o, k, v) => { o[k] = v; };
{ let s = ''; for (let n = 0; n < 40; n++) for (const o of keyed) { const parts = [pick(o, 'ki' + 'nd'), pick(o, ['fl', 'ag'].join('')), pick(o, sym), pick(o, '1' + '2'), pick(o, 'no' + n % 3), pick(o, 'toString') === Object.prototype.toString]; if (n === 39) s += parts.map(String).join() + ';'; give(o, 'fl' + 'ag', n); give(o, sym, n); give(o, 'new' + n % 4, n); } print(s); }
{ const odd = [null, undefined, true, 1.5, -1, 7n, [1], { toString: () => 'kind' }, -0, NaN]; print(odd.map(k => { let r = []; for (let i = 0; i < 30; i++) r = [String(pick(keyed[i % 24], k)), String(pick('text', k)), String(pick([5, 6], k))]; return r.join(); }).join('|')); }
{ const errors = []; for (const o of [null, undefined]) for (const f of [() => pick(o, 'a'), () => give(o, 'a', 1), () => o.kind]) try { f(); } catch (e) { errors.push(e.constructor.name); } print(errors.join()); }
// Objects as tables: counts, deletions, keys that come and go.
{ const words = []; for (let i = 0; i < 600; i++) words.push('w' + i * 7919 % 97); const d = {}, e = Object.create(null); for (let n = 0; n < 5; n++) for (const w of words) { d[w] = (d[w] || 0) + 1; e[w] = (e[w] ?? 0) + 1; if (w === 'w13') delete d.w14; } print(d.w1, d.w14, e.w14, Object.keys(d).length, 'w15' in d, d.toString === Object.prototype.toString); for (const w of words) if (w > 'w5') delete e[w]; print(Object.keys(e).sort().join()); }
{ const t = {}; let hits = 0; for (let i = 0; i < 300; i++) t['k' + i] = i; for (let n = 0; n < 30; n++) for (let i = 0; i < 300; i += 7) hits += t['k' + i]; delete t.k7; t.k7 = 'back'; t.k14 = 'changed'; Object.prototype.k21 = 'below'; delete t.k21; print(hits, t['k' + 7], t['k' + 14], t['k' + 21]); delete Object.prototype.k21; print(t['k' + 21]); }
// Private names of a class evaluated more than once are different names.
const makeClass = n => class { #a = n; #b; static #count = 0; constructor(b) { this.#b = b; this['pub' + b % 7] = 1; } get sum() { return this.#a + this.#b; } add(k) { this.#a += k; return this; } #hidden(k) { return this.#a * k; } times(k) { return this.#hidden(k); } get #acc() { return this.#b * 2; } set #acc(v) { this.#b = v; } twice() { this.#acc = this.#acc; return this.#b; } static same(o) { return #a in o; } static try(o) { try { return o.#a; } catch (e) { return e.constructor.name; } } static put(o) { try { o.#a = 1; return 'put'; } catch (e) { return e.constructor.name; } } };
{ const K = [makeClass(1), makeClass(2), makeClass(3)]; let s = 0, r = []; for (let n = 0; n < 50; n++) for (const C of K) for (let b = 0; b < 9; b++) { const o = new C(b); s += o.add(b).add(1).sum + o.times(2) + o.twice(); if (n === 49 && b === 3) r.push(K.map(D => D.same(o) + D.try(o) + D.put(o)).join('/')); } print(s, r.join(' ')); }
print(makeClass(1).try(new Proxy(new (makeClass(1))(1), {})), makeClass(1).try({}));
// Truth and equality of everything.
const things = [undefined, null, true, false, 0, -0, 1, -1, NaN, 0.5, 2 ** 31, 2 ** 31 - 1, 1e300, '', 'a', 'a' + '', ['a'][0].concat(''), 'ab'.slice(0, 1), 'long text that is no short one at all'.slice(0, 30), 'long text that is no short one' + '', '\u4e2d', '1', 0n, 1n, BigInt(1), 2n ** 70n, 2n ** 70n, sym, Symbol('s'), {}, [], [0], x => x, made[0], /a/, new Boolean(false), new String('')];
const truth = v => v ? 1 : 0, not = v => !v, both = (a, b) => (a && b, a || b, a === b), differ = (a, b) => a !== b ? 1 : 0, cond = (a, b) => { if (a === b) return 'x'; return '.'; };
{ let s = ''; for (let n = 0; n < 6; n++) { s = ''; for (const v of things) { let t = 0; if (v) t++; while (v && t < 3) t++; s += truth(v) + (not(v) ? 'n' : 'y') + t; } } print(s); }
{ let s = ''; for (let n = 0; n < 4; n++) { s = ''; for (const a of things) { for (const b of things) { s += cond(a, b); if (differ(a, b) === (both(a, b) ? 1 : 0)) s += '!'; } s += '\n'; } } print(s); }
// Functions made again in every call of another one, by themselves and in turn; loops entered again and again.
const nested = n => { const f = k => k < 2 ? k : f(k - 1) + f(k - 2), odd = k => k === 0 ? 0 : even(k - 1), even = k => k === 0 ? 1 : odd(k - 1); return f(n) + even(n); };
{ let s = 0; for (let i = 0; i < 300; i++) s += nested(i % 12); print(s); }
const loops = (n, a) => { let s = 0; for (let i = 0; i < n; i++) { for (let k = 0; k < 40; k++) s += (k & i) + a; if (s > 1e9) s = s / 2; } for (let k = n; k > 0; k--) s ^= k; return s; };
{ let s = 0; for (let i = 0; i < 80; i++) s += loops(i, 1); s += loops(50, 0.5) + loops(50, '1').length; for (let i = 0; i < 20; i++) s += loops(60, 2); print(s); }
// Strings of all lengths that are equal, or differ in one place, and none of which is the shared copy of its text.
{ const base = 'abcdefghijklmnopqrstuvwxyz0123456789', eq = (a, b) => a === b ? 1 : 0; let r = ''; for (let n = 0; n <= 34; n++) { let s = 0; for (let k = 0; k <= n; k++) { const a = (base.slice(0, n) + '!').slice(0, -1), b = (base.slice(0, k) + (k < n ? '_' : '') + base.slice(k + 1, n) + '!').slice(0, -1); for (let i = 0; i < 6; i++) s = s * 3 % 9973 + eq(a, b) + eq(b, a) * 2 + eq(a, base.slice(0, n)); } r += s + ' '; } print(r); }
