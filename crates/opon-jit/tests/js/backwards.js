// Array methods that go from the end, with callbacks that are cold, hot and built in, over arrays that change under them.
const say = typeof print === 'function' ? print : console.log, A = Array.from({ length: 40 }, (_, i) => i * 7 % 41), t = f => { try { return f(); } catch (e) { return e.name + ':' + e.message; } };
const last = (a, f, me) => a.findLast(f, me), at = (a, f, me) => a.findLastIndex(f, me), red = (a, f, ...r) => a.reduceRight(f, ...r), over = n => x => x > n, sum = (r, x) => r + x, seen = [];
for (let r = 0; r < 400; r++) {
  const out = [last(A, over(r % 45)), at(A, over(r % 45)), red(A, sum), red(A, sum, 'x').length, red(A, (s, x, i, a) => s * 3 + x * i + a.length | 0, 1)];
  const change = A.slice(), log = []; out.push(last(change, (x, i, a) => { if (i === 30) a.length = 12; if (i === 5) a.push(1, 2); log.push(x); return i === 3; }), log.length, log[15], log[30]);
  const holes = [1, , 3, , 5]; if (r % 3 === 0) holes[7] = 7; out.push(red(holes, (s, x, i) => s + ':' + i + x, ''), red(holes, sum), last(holes, x => x === undefined), at(holes, x => x === undefined));
  out.push(t(() => red([], sum)), red([], sum, 4), red([9], sum), last([], over(1)), at([], over(1)), t(() => red([, ,], sum)), t(() => last(A, x => { if (x === 20) throw new Error('stop ' + r % 2); return false; })));
  out.push(last(A, function (x) { return x === this.want; }, { want: 14 }), at(A, function (x) { return x === this.want; }, { want: 14 }), red(A, (s, x) => s + red([x, 1], sum), 0), at('abc'.split(''), c => c === 'b'), at({ length: 3, 1: 'q' }.x || [0.5, 1.5], x => x < 1), last(new Float64Array([1, 2, 3]), x => x < 3));
  const text = out.join(); if (seen.at(-1) !== text) { seen.push(text); if (seen.length < 50) say(r, text); }
}
{ const p = Object.create(Array.prototype); p[1] = 'up'; const h = [0, , 2]; Object.setPrototypeOf(h, p); for (let r = 0; r < 300; r++) { const x = [last(h, x => x === 'up'), at(h, x => x === 'up'), red(h, sum, '')].join(); if (r % 100 === 0) say(x); } delete p[1]; }
for (let r = 0; r < 300; r++) { const x = String(t(() => red(A, r < 200 ? sum : null))); if (r % 60 === 0) say(x.split(':')[0]); }
{ // `Array.from` of plain arrays, which may be a copy, and of what only looks like one.
  const show = a => a.length + ':' + Object.keys(a).join() + '=' + a.map(String).join() + (Array.isArray(a) ? Object.getPrototypeOf(a) === Array.prototype : ''); class S extends Array { }
  const far = [1]; far[3000] = 2; const tail = [1, 2]; tail.length = 5; const own = [1, 2]; own.x = 1;
  for (let r = 0; r < 3; r++) for (const a of [[], [1, , 3], [1.5, 'a', null], tail, own, S.of(1, 2), Object.freeze([1, 2])]) { const c = Array.from(a); say(show(c), c === a, Array.from(a, x => x + '!').length, show(S.from(a)), S.from(a) instanceof S); c.push(9); c[0] = 'new'; say(a.length, a[0]); }
  say(Array.from(far).length, Array.from(far)[1500], 1500 in Array.from(far), Array.from.call(Object, [1, 2]).length, show(Array.from(new Set([1, 2, 1]))), Array.from('aé😀').length); const big = Array.from({ length: 300 }, (_, i) => i); say(Array.from(big).reduce(sum));
  Array.prototype[1] = 'up'; say(show(Array.from([1, , 3]))); delete Array.prototype[1]; const it = Array.prototype[Symbol.iterator]; Array.prototype[Symbol.iterator] = function* () { yield 'patched'; }; const p = Array.from([1, 2]); Array.prototype[Symbol.iterator] = it; say(show(p));
}
{ // `Array.from` of what iterators give, straight and with something in the way.
  const m = new Map([['a', 1], ['b', 2], ['c', 3]]), s = new Set([3, 1, 2]), j = x => JSON.stringify(x), big = new Map(Array.from({ length: 500 }, (_, i) => [i, i * 2]));
  for (let r = 0; r < 3; r++) say(j([Array.from(m), Array.from(m.keys()), Array.from(m.values()), Array.from(m.entries()), Array.from(s), Array.from(s.entries()), Array.from('aé😀'), Array.from([4, , 5].values()), Array.from([4, 5].entries()), Array.from(new Uint8Array(3)), Array.from(new Map), Array.from(m.values(), x => x + 1)]), Array.from(big.values()).length, Array.from(big.values())[499]);
  const it = m.values(); it.next(); say(j(Array.from(it)), j(Array.from(it)), j(Array.from(m.values().map(x => x * 2)))); class S extends Array { } say(Array.from.call(S, s) instanceof S, j(Array.from.call(S, s)), j(Array.from.call(function () { return { length: 9 }; }, s)));
  const P = Object.getPrototypeOf(m.values()), next = P.next; P.next = function () { const x = next.call(this); return x.done ? x : { done: false, value: [x.value] }; }; say(j(Array.from(m.values()))); P.next = next; say(j(Array.from(m.values())));
  // Small maps and sets, whose tables are searched from the start.
  const keys = ['x', 'xy', 'x' + 'y', 1, 1.0, -0, 0, NaN, 10n, 10n ** 20n, 10n ** 20n, null, undefined, m, true, '1'], t = new Map, u = new Set; for (const [i, k] of keys.entries()) { t.set(k, i); u.add(k); say(t.size, t.get(k), u.has(k), t.get('xy'), t.get(0), t.has(-0), t.get(NaN), t.get(10n), t.has(11n)); }
  for (const k of keys) { t.delete(k); u.delete(k); say(t.size, u.size, t.has(k), [...t.values()].join()); } for (let i = 0; i < 30; i++) { t.set(i % 11, i); if (i % 3 === 0) t.delete((i * 7) % 11); } say(j([...t])); const w = new Map([[1, 1], [2, 2], [3, 3]]); const seen = []; for (const [k] of w) { seen.push(k); w.delete(k); if (k < 9) w.set(k + 3, 0); } say(seen.join(), w.size);
}
