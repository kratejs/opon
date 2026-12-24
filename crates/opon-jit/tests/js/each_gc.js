// Callbacks that built-ins repeat, small enough to run while garbage is collected all the time: each makes values that only the built-in still holds.
const say = typeof print === 'function' ? print : console.log, t = f => { try { return f(); } catch (e) { return 'threw ' + (e && e.message !== undefined ? e.message : e); } }, S = JSON.stringify;
const make = (n, tag) => Array.from({ length: n }, (_, i) => ({ tag: tag + i, n: i })), A = make(5, 'a'), M = new Map(A.map(o => [o.tag + '!', { o }])), ST = new Set(A.map(o => o.tag + '?')), TA = Float64Array.of(1.5, 2, 3);
const inner = (x, y) => ({ tag: x.tag + y, n: 0 }), litter = () => { for (let i = 0; i < 4; i++) [i, { i }, 'x' + i]; };
const kinds = {
  fresh: (x, i) => { litter(); return { tag: x.tag + '/' + i, n: x.n + 1 }; }, rest: (...r) => { litter(); return { tag: r.length + r[0].tag, n: 1 }; }, tail: function (x, i) { 'use strict'; litter(); return inner(x, i); },
  nested: x => ({ tag: [x, x].map(y => y.tag + [y.tag].reduce((a, b) => a + b, '-')).join('+'), n: 2 }), caught: x => { try { if (x.n > 2) throw { tag: 'c' + x.tag, n: 3 }; return x; } catch (e) { litter(); return e; } finally { litter(); } },
};
for (const [k, f] of Object.entries(kinds)) {
  say(k, S(A.map(f)), S(A.filter(f).length), S(A.flatMap(x => [f(x, 1), f(x, 2)]).map(o => o.tag)), S(Array.from({ length: 3, 0: A[0], 1: A[1], 2: A[2] }, f)));
  say(S(A.reduce((r, x, i) => ({ tag: r.tag + f(x, i).tag, n: i }))), S(A.reduceRight((r, x, i) => { const v = f(x, i); return { tag: v.tag + r.tag, n: r.n }; }, { tag: '|', n: 8 })), S(A.find((x, i) => f(x, i).tag.length > 99) ?? 'none'), S(A.findLast((x, i) => f(x, i).tag.length > 0)));
  const seen = []; A.forEach((x, i) => { seen.push(f(x, i).tag); }); M.forEach((v, key) => { seen.push(key + f(v.o, 0).tag); }); ST.forEach(v => { seen.push(f({ tag: v + 1, n: 0 }, 0).tag); }); say(seen.join());
  const gen = function* () { for (let i = 0; i < 4; i++) yield { tag: 'g' + i, n: i }; }; say(S(gen().map(f).filter(x => x.tag.length).take(3).toArray()), S(gen().reduce((r, x) => ({ tag: r.tag + f(x, 7).tag, n: 0 }))), S(gen().find(x => f(x, 1).tag === 'none') ?? 'none'), gen().some(x => x.n === 2), gen().every(x => f(x, 0)));
}
say([...TA.map((x, i) => { litter(); return x + i; })].join(), TA.reduce((r, x) => { litter(); return r + ':' + x; }, 'r'), TA.find(x => { litter(); return x > 1.7; }));
// Lists that change, errors and closed iterators.
const c = make(4, 'c'), got = []; c.forEach((x, i) => { got.push(x.tag); if (i === 0) c.push({ tag: 'new', n: 0 }); if (i === 1) c.length = 3; litter(); }); say(got.join());
const m = new Map([['k1', { v: 1 }], ['k2', { v: 2 }]]), keys = []; m.forEach((v, k) => { keys.push(k + v.v); if (v.v < 5) { m.delete(k); m.set(k + 'n', { v: v.v + 2 }); } litter(); }); say(keys.join());
const log = [], closing = { __proto__: Iterator.prototype, i: 0, next() { return { done: false, value: { tag: 'i' + this.i++ } }; }, return() { log.push('closed' + this.i); return {}; } };
say(t(() => closing.forEach(x => { litter(); if (x.tag === 'i2') throw new Error('at ' + x.tag); })), t(() => A.map(x => { if (x.n === 3) throw { message: 'obj' + x.tag }; return { x }; })), log.join());
const deep = n => n ? [{ n }].map(o => { litter(); return deep(o.n - 1) + 1; })[0] : 0; say(deep(12)); let sum = 0; for (let i = 0; i < 20; i++) sum += A.map(x => ({ q: x.n + i })).reduce((r, x) => r + x.q, 0); say(sum);
