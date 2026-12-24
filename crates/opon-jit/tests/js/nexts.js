// A user's `next` runs on a frame of its own, or built into the loop that calls it.
const out = [], show = (...a) => out.push(a.join(' '));
const iter = next => ({ next, [Symbol.iterator]() { return this; } });
const count = n => { let i = 0; return iter(() => i < n ? { value: i++, done: false } : { value: undefined, done: true }); };
class Range { constructor(a, b) { this.at = a; this.end = b; } [Symbol.iterator]() { return this; } next() { if (this.at >= this.end) return { done: true, value: 'end' }; return { value: this.at++, done: false }; } return() { this.closed = (this.closed || 0) + 1; return {}; } }
const sum = it => { let s = 0; for (const x of it) s = s * 3 + x | 0; return s; };
for (let k = 0; k < 40; k++) { const a = sum(count(30)), b = sum(new Range(0, 30)); if (a !== b || k % 20 === 0) show('sum', a, b); }
// What `next` keeps: `this`, arguments, a rest parameter, defaults, tail calls.
(function () { 'use strict';
  let calls = 0; const make = n => { calls++; return n < 25 ? { value: n, done: false } : { value: 0, done: true }; };
  const tail = () => { let i = 0; return iter(function () { return make(i++); }); };
  const twice = () => { let i = 0; const inner = function (n) { return make(n); }; return iter(function () { return inner(i++); }); };
  const args = () => { let i = 0; return iter(function (a = 'none', ...rest) { return i < 20 ? { value: [a, rest.length, arguments.length, this.next.length, i++].join('/'), done: false } : { done: true }; }); };
  for (let k = 0; k < 40; k++) { const a = sum(tail()), b = sum(twice()); let s = ''; for (const x of args()) s = x; if (k % 20 === 0) show('tail', a, b, s, calls); }
})();
// Exceptions from `next`, from getters of the result, from the body; who closes what.
const failing = (at, how) => { let i = 0; const it = iter(() => { if (i++ === at) return how(); return { value: i, done: false }; }); it.closed = 0; it.return = () => { it.closed++; return {}; }; return it; };
const ways = { throws: () => { throw new Error('next'); }, done: () => ({ get done() { throw new Error('done'); } }), value: () => ({ done: false, get value() { throw new Error('value'); } }), number: () => 5, nothing: () => { }, end: () => ({ done: 1 }) };
for (let k = 0; k < 40; k++) for (const w in ways) { const it = failing(k % 7 + 3, ways[w]); let s = 0, e = 'none', f = 0; try { for (const x of it) { try { s += x; } finally { f++; } } } catch (x) { e = x.constructor.name + ':' + x.message; } if (k % 13 === 0) show(w, s, e, f, it.closed); }
for (let k = 0; k < 40; k++) { const it = failing(100, ways.end); let s = 0; for (const x of it) { if (x > 20) break; if (x % 2) continue; s += x; } const r = new Range(0, 50); let e = ''; try { for (const x of r) if (x === 17) throw 'body'; } catch (x) { e = x; } if (k % 20 === 0) show('close', s, it.closed, e, r.closed, r.at); }
// Patterns, where the end comes in the middle, and which stop early.
for (let k = 0; k < 60; k++) { const r = new Range(0, 5); const [a, b, ...c] = r, [d, e, f, g = 'g', h] = new Range(0, 2), [i, , j] = count(9); if (k % 29 === 0) show('pattern', a, b, c, d, e, f, g, h, i, j, r.closed); }
// The function changes, in one loop and between loops; so do the sorts of iterators.
const list = [() => count(12), () => new Range(3, 9), () => [1, 2, 3], () => new Map([[1, 2]]).values(), () => (function* () { yield 5; yield* new Range(1, 4); })(), () => iter((() => { let i = 0; return () => ({ value: i, done: i++ > 5 }); })())];
let all = 0; const any = it => { let s = 0; for (const x of it) s = s * 5 + x | 0; return s; };
for (let k = 0; k < 200; k++) all = all * 7 + any(list[(k < 90 ? 0 : k) % list.length]()) | 0; show('mixed', all);
{ const it = count(50), first = it.next; let n = 0; for (const x of it) { if (x === 10) it.next = () => ({ done: true }); n++; } show('replaced', n, first === it.next); }
// Iterators that use iterators, and one that steps itself.
const map = (it, f) => { const i = it[Symbol.iterator](); return iter(() => { const { done, value } = i.next(); return done ? { done, value: undefined } : { done, value: f(value) }; }); };
const filter = (it, f) => { const i = it[Symbol.iterator](); return iter(() => { for (; ;) { const r = i.next(); if (r.done || f(r.value)) return r; } }); };
const flat = it => { let inner = []; const o = it[Symbol.iterator](); let i = inner[Symbol.iterator](); return iter(() => { for (; ;) { const r = i.next(); if (!r.done) return r; const n = o.next(); if (n.done) return n; i = n.value[Symbol.iterator](); } }); };
const nested = n => iter((() => { let i = 0; return () => { let s = 0; for (const x of new Range(0, i)) s += x; return { value: s, done: i++ >= n }; }; })());
for (let k = 0; k < 40; k++) { const a = sum(filter(map(new Range(0, 60), x => x * 3), x => x % 2)), b = sum(flat(map(count(9), x => new Range(0, x)))), c = sum(nested(12)); if (k % 20 === 0) show('nested', a, b, c); }
{ let left = 0, s = 0, n = 0; const self = iter(() => { if (left <= 0) return { done: true }; let sum = left--; for (const x of self) sum += x; return { value: sum, done: false }; }); for (let k = 0; k < 40; k++) { left = 9; for (const x of self) { s = s * 3 + x | 0; n++; } } show('self', s, n, left); }
// Endless recursion through `next` ends as any other.
{ const deep = iter(() => { for (const x of deep) return { value: x, done: false }; }); for (let k = 0; k < 3; k++) { let e; try { for (const x of deep) break; } catch (x) { e = x instanceof RangeError; } show('deep', e); } }
// Functions that do not simply return: async, generators, classes, bound ones, proxies, built-ins.
const odd = { async: iter(async () => ({ value: 1, done: true })), generator: iter(function* () { yield 1; }), class: iter(class { }), bound: iter(function () { return { value: this.v++, done: this.v > 9 }; }.bind({ v: 1 })), proxy: iter(new Proxy(() => ({ done: true }), {})), builtin: iter(Object), callable: iter([][Symbol.iterator]().next), missing: iter(undefined) };
for (let k = 0; k < 14; k++) for (const o in odd) { let n = 0, e = 'none'; try { for (const x of odd[o]) if (++n > 4) break; } catch (x) { e = x.constructor.name; } if (k === 0 || k === 13) show(o, n, e); }
// Values that live across the call, of every representation, and allocation under way.
for (let k = 0; k < 30; k++) { let i = 1, d = 0.5, b = true, s = 'x', o = { p: 1 }; for (const x of new Range(0, 25)) { i += x; d *= 1.5; b = !b; if (x % 8 === 0) s += [x]; o = { p: o.p + x, q: o.q ? 1 : 2 }; } if (k % 15 === 0) show('kept', i, d, b, s, o.p, o.q); }
// Result objects that are kept, frozen, shared or changed later.
{ const kept = []; const it = iter((() => { let i = 0; return () => { const r = { value: i, done: i++ > 30 }; if (i % 9 === 0) kept.push(r); return r; }; })()); let s = 0; for (const x of it) { s += x; if (kept.length) kept[kept.length - 1].value++; } show('kept results', s, kept.map(r => r.value + ':' + r.done)); }
{ const r = { value: 0, done: false }; let s = 0; for (const x of iter(() => { r.value++; r.done = r.value > 40; return r; })) s += x; show('one result', s); }
{ for (let k = 0; k < 40; k++) { if (k === 30) Object.prototype.done = true; let n = 0; for (const x of iter(() => ({ value: 1 }))) if (++n > 5) break; if (k % 10 === 9) show('inherited', n); } delete Object.prototype.done; }
{ let s = 0; for (const o of [0, '', null, NaN, 0n, -0, 1, 'a', 2n, [], Symbol()]) for (let k = 0; k < 12; k++) { let n = 0; for (const x of iter(() => ({ done: o, value: x_ }))) if (++n > 2) break; s = s * 3 + n | 0; } var x_ = 1; show('truth', s); }
// Where an error in `next` says it is.
{ const where = iter(function next() { return { value: new Error('here').stack.split('\n').length, done: false }; }); let a = 0, n = 0; for (const x of where) { a = x; if (++n > 60) break; } show('stack', a > 2); }
(typeof print === 'function' ? print : console.log)(out.join('\n'));
