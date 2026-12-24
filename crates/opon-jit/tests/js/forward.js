// Calls that go through `call`, `apply`, bound functions and lists of arguments are built in place where the function at the
// end is known. It can change, be none, or look at `this`, its arguments and the stack.
const show = v => v === undefined ? 'undefined' : v === globalThis ? 'global' : typeof v === 'object' && v !== null ? JSON.stringify(v) : typeof v + ':' + String(v);
const run = f => { try { return show(f()); } catch (e) { return e.name || 'threw ' + show(e); } };
const N = 400, log = [];
const add = function (a, b) { return this.k + a + b; }, sub = function (a, b) { return this.k - a - b; }, O = { k: 1 };
{ let s = 0; for (let i = 0; i < N; i++) s += add.call(O, i, 1) + add.apply(O, [i, 2]); print('known', s); }
{ const one = (f, o, a, b) => f.call(o, a, b), two = (f, o, a, b) => f.apply(o, [a, b]), three = (f, a, b) => f(...[a, b]); let s = 0; const out = [];
  for (const f of [add, sub]) for (let i = 0; i < N; i++) { s += one(f, O, i, 1) + two(f, O, i, 2); } print('one, then another', s);
  for (const f of [add, sub, Math.max, function () { return arguments.length + '' + [...arguments]; }, (...r) => r.length, class {}, null, 5, {}, async () => 1, function* () { }, one.bind(null, add, O), new Proxy(add, {})]) for (const o of [O, 5, null, undefined]) out.push(run(() => typeof one(f, o, 1, 2)), run(() => typeof two(f, o, 1, 2)), run(() => typeof three(f, 1, 2)));
  print(out.join()); }
// `this` as it is in strict code, and turned into an object in sloppy code.
{ const strict = function () { 'use strict'; return this; }, sloppy = new Function('return typeof this + (this === globalThis)'); const all = [undefined, null, 1, 'x', true, O], out = [];
  for (let i = 0; i < N; i++) { out.length = 0; for (const t of all) out.push(show(strict.call(t)), show(strict.apply(t)), sloppy.call(t), sloppy.apply(t, null)); out.push(show(strict.call()), sloppy.call(), show(strict.apply())); } print(out.join()); }
// Bound: arguments in front, twice, of built-in functions, constructed, and one that never binds the same.
{ const f = add.bind({ k: 10 }, 5), g = add.bind({ k: 20 }).bind({ k: 99 }, 7), h = Math.max.bind(null, 3), c = f.call.bind(add), A = class { constructor(a, b) { this.v = [a, b]; } }.bind(null, 1); let s = 0, v;
  for (let i = 0; i < N; i++) { s += f(i) + g(i) + h(i) + c(O, i, 1) + f.call(null, i) + f.apply({ k: 7 }, [i]) + add.bind(O, i)(1); v = new A(i); } print('bound', s, show(v), f.name, f.length); }
// Lists: missing, too short, too long, with holes, not arrays, changed in between, with an iterator that was replaced later.
{ const f = function (a, b, c) { return `${a},${b},${c},${arguments.length}`; }, p = (a, b = 'd', ...r) => `${a},${b},${r.length},${r}`; const lists = [undefined, null, [], [1], [1, 2, 3, 4, 5], [1, , 3], { length: 2, 0: 'x' }, new Uint8Array([7, 8]), 'no', 5], out = [];
  for (let i = 0; i < 60; i++) { out.length = 0; for (const l of lists) out.push(run(() => f.apply(null, l)), run(() => p.apply(null, l)), run(() => f(...l))); } print(out.join('|'));
  const q = (x, y) => { const l = [x, y]; if (x === 300) l.push(9); return f(...l) + p(...l) + f.apply(null, l); }; let r = ''; for (let i = 0; i <= 301; i++) { const v = q(i, 'y'); if (i > 298) r += v + ' '; } print(r);
  const it = Array.prototype[Symbol.iterator]; Array.prototype[Symbol.iterator] = function* () { yield 'patched'; }; const s = q(1, 2); Array.prototype[Symbol.iterator] = it; print(s, q(1, 2)); }
// What is called may throw, call itself, and see who called it; the way there may be replaced.
{ const boom = function (n) { if (n === 350) throw new Error('at ' + this.k); return n; }; let caught = '', s = 0; for (let i = 0; i < N; i++) { try { s += boom.call(O, i) + boom.apply(O, [i]) + boom(...[i]); } catch (e) { caught += e.message + e.stack.split('\n').filter(l => /boom/.test(l)).length; } } print(s, caught);
  const fib = function (n) { return n < 2 ? n : fib.call(this, n - 1) + fib.apply(this, [n - 2]); }; print(fib.call(null, 17));
  const own = function (a) { return a; }; let t = 0; const f = i => own.call(null, i); for (let i = 0; i < N; i++) t += f(i); own.call = (_, i) => { log.push(i); return -1; }; t += f(3); delete own.call; const old = Function.prototype.call; Function.prototype.call = function () { return 1000; }; t += f(4); Function.prototype.call = old; print(t, f(5), log.join()); }
// Closures of one function, and methods borrowed from prototypes.
{ const make = k => function (a) { return this.k * k + a; }, fs = [make(1), make(2), make(3)]; let s = 0; for (let i = 0; i < N; i++) s += fs[i % 3].call(O, i) + fs[i % 3].apply(O, [i]); const has = (o, k) => Object.prototype.hasOwnProperty.call(o, k), list = (...a) => Array.prototype.slice.call(a, 1).join(''); let n = 0, l; for (let i = 0; i < N; i++) { n += has(O, i & 1 ? 'k' : 'z') + Math.max.apply(null, [i, 5]); l = list(i, 'a', 'b'); } print(s, n, l, run(() => has(null, 'k'))); }
// A receiver whose parts change while the arguments are made.
{ const o = { k: 5, f(a, b) { return this.k + a + b; } }; let s = 0; for (let i = 0; i < N; i++) s += o.f.call(o, i, i === 390 ? (o.f = () => 0, o.k = 1000) : 1); print(s); }
// Lists that nobody has seen being made: always as long, then longer, shorter, with holes, sparse, or no array any more.
{ const f = (a, b, c) => `${a}${b}${c}`, g = function () { return arguments.length + [].join.call(arguments, ''); }, use = l => f(...l) + g(0, ...l) + [...l, 'z'].length + new Array(...l, 1).length; const lists = Array.from({ length: 300 }, (_, i) => [i, 'b', i + 1]); let h = ''; for (const l of lists) h = use(l);
  const others = [[], [1], [1, 2], [1, , 3], [, , ,], [1, 2, 3, 4], Array.from({ length: 20 }, (_, i) => i), 'abc', new Set([7, 8, 9]), Object.assign([], { 5: 1 }), (() => { const a = []; a[1e6] = 1; a.length = 3; return a; })(), Object.freeze([4, 5, 6])]; print(h, others.map(l => run(() => use(l))).join('|'), run(() => use(null)), use([1, 2, 3])); }
// `f(...list)` without a copy: the list changes during the call, has holes or is long, and what is called may be anything.
{ const show2 = (...a) => a.length + ':' + a.map(String).join(), pass = (f, ...a) => f(...a), over = (f, a) => f(...a), clear = (a, ...r) => { const n = r.length; return n + show2(...r); }; let r; const fs = [show2, Math.max, plus => plus, function () { return arguments.length; }, (a, b) => a + b, show2.bind(null, 'x'), String.fromCharCode]; for (let i = 0; i < 400; i++) r = fs.map((f, k) => k === 6 ? f(...[65, 66]) : pass(f, ...(i % 3 ? [i, 2, 3] : [i]))); print(r.join('|'));
  const lists = [[], [1, , 3], [, ,], Object.assign([1], { length: 4 }), Array.from({ length: 70000 }, (_, i) => i & 7), [undefined, null], Object.freeze([1, 2])]; for (let i = 0; i < 300; i++) over(show2, [i, 1]); print(lists.map(l => over((...a) => a.length + ',' + a[1] + ',' + (1 in a), l)).join('|'), lists.slice(0, 4).map(l => over(function () { return arguments.length + ',' + (0 in arguments) + ',' + arguments[2]; }, l)).join('|'));
  const l = [1, 2, 3], eat = (...a) => { l.length = 0; return a.join(); }; let t = ''; for (let i = 0; i < 300; i++) { l.push(1, 2, 3); t = over(eat, l); } print(t, l.length, run(() => over(5, [1])), run(() => over(null, [1])), run(() => over(show2, 5)), run(() => over(() => { throw new RangeError(); }, [1, 2])), clear(1, 2, 3)); }
