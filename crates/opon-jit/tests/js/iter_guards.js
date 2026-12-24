// What a loop with a step built in place has to check, one thing at a time. Each case has a function of its own that sees only this sort of iterator.
const out = [], fresh = f => (0, eval)('(' + f + ')'), N = 260;
const run = (name, f) => { let s = 7; for (let k = 0; k < N; k++) { const r = String(f(k)); for (let i = 0; i < r.length; i++) s = s * 31 + r.charCodeAt(i) | 0; if (k === 3 || k === N - 1) out.push(name + ' ' + k + ' ' + r); } out.push(name + ' all ' + s); };
const iter = (next, more) => ({ next, [Symbol.iterator]() { return this; }, ...more });
{ // An error in `next` ends the iteration: nobody calls `return`, in a pattern either.
  const f = fresh(it => { let a, b, c; try { [a, b, c] = it; } catch (e) { return [a, b, c, e.message]; } return [a, b, c]; });
  run('threw', k => { let i = 0, closed = 0; const at = k % 40 < 30 ? 9 : k & 3; const r = f(iter(() => { if (i === at) throw new Error('at ' + i); return { value: i++, done: false }; }, { return() { closed++; return {}; } })); return r + '/' + closed; });
  const g = fresh(it => { let s = 0; try { for (const x of it) s += x; } catch (e) { s += e; } return s; });
  run('threw in a loop', k => { let i = 0, closed = 0; const r = g(iter(() => { if (i > 5) throw 'x'; return { value: i++, done: false }; }, { return() { closed++; } })); return r + closed; });
}
{ // `return f()` in strict code, where `f` then does something new.
  const f = fresh(it => { let s = 0; for (const x of it) s = s * 3 + x | 0; return s; });
  const next = (function () { 'use strict'; const make = o => { const v = o.at++; if (v > 6 && o.odd) { o.odd = [v]; return { value: o.odd[0] * 2, done: v > 9 }; } return { value: v, done: v > 8 }; }; return function () { return make(this); }; })();
  run('tail', k => f({ at: 0, odd: k > 200, next, [Symbol.iterator]() { return this; } }));
  const last = fresh(function () { 'use strict'; const big = o => { let v = o.at++; for (let i = 0; i < 3; i++) v += i & o.mask; return o.text && v > 5 ? { value: o.text, done: false, at: v > 7 ? o.text = '' : 0 } : { value: v, done: v > 12 }; }; return function () { return big(this); }; })();
  run('tail loop', k => { const g = f; let s = ''; const o = { at: 0, mask: 1, text: k > 220 ? 'text' : '', next: last, [Symbol.iterator]() { return this; } }; for (const x of o) s += x; return s + g({ at: 0, mask: 0, text: '', next: last, [Symbol.iterator]() { return this; } }); });
}
{ // What only the way out of the loop needs.
  const f = fresh((it, d, e) => { const kept = [d], more = d * 1.5; for (const x of it) { return x; } return kept[0] + '|' + more + '|' + e; });
  run('way out', k => { let i = 0; return f(iter(() => ({ value: 'v' + i, done: i++ >= (k % 5 ? 1 : 0) })), k, 'e' + k); });
  const g = fresh((it, d, e) => { const kept = [d], more = d * 1.5; for (const x of it) { return x; } return kept[0] + '|' + more + '|' + e; });
  run('way out of a generator', k => g((function* () { if (k % 5) yield 'v' + k; })(), k, 'e' + k));
}
{ // Somebody else's `next` for generators, for a while.
  const f = fresh(g => { let s = 0; for (const x of g) s = s * 3 + x | 0; return s; }), h = fresh(g => { let s = 0, r; while (!(r = g.next()).done) s = s * 3 + r.value | 0; return s; });
  function* count(n) { for (let i = 0; i < n; i++) yield i; } const proto = Object.getPrototypeOf(count.prototype), own = proto.next; let n = 0;
  const other = function (v) { n++; const r = own.call(this, v); return { value: r.value * 2, done: r.done }; };
  run('patched', k => { if (k === 150) proto.next = other; if (k === 170) proto.next = own; const r = [f(count(7)), h(count(7)), n]; return r; });
  proto.next = own; run('own next', k => { const g = count(6); if (k > 200) g.next = other; return [f(g), g.next === own, n]; });
}
{ // What results inherit. Last, as it changes `Object.prototype` for a while.
  const f = fresh(it => { let n = 0; for (const x of it) { n += x; if (n > 9) break; } return n; }), plain = { done: false, value: 1 };
  run('inherited done', k => { if (k === 150) Object.prototype.done = true; if (k === 170) delete Object.prototype.done; if (k === 190) Object.prototype.done = 0; if (k === 200) delete Object.prototype.done; return f(iter(() => ({ value: 1 }))); });
  const g = fresh(it => { let n = 0; for (const x of it) { n += x === undefined ? 100 : x; if (n > 300) break; } return n; });
  run('inherited value', k => { let i = 0; if (k === 150) Object.prototype.value = 5; if (k === 170) delete Object.prototype.value; return g(iter(() => ({ done: i++ > 3 }))); });
}
{ // A pattern asks an iterator that has ended no more, nor one that threw.
  const f = fresh(it => { const [a, b, c, d = 'd', ...e] = it; return [a, b, c, d, e.length]; });
  run('ended', k => { let calls = 0; const o = iter(() => ({ value: calls, done: ++calls > (k < 200 ? 9 : k & 3) })); return f(o) + '/' + calls; });
  const g = fresh(it => { const [a, b, c] = it; return [a, b, c]; });
  run('ended generator', k => { let runs = 0; return g((function* () { runs++; yield 1; if (k < 200) yield 2; runs++; if (k < 200) yield 3; })()) + '/' + runs; });
}
(typeof print === 'function' ? print : console.log)(out.join('\n'));
