// Steps of generators: the quick way, and everything it leaves to others, in the middle of a loop that is in use.
const out = [], say = (...a) => out.push(a.map(x => typeof x === 'string' ? x : JSON.stringify(x)).join(' '));
function* count(n) { for (let i = 0; i < n; i++) yield i; }
const sum = it => { let s = 0; for (const x of it) s += typeof x === 'number' ? x : 1; return s; };
for (let i = 0; i < 30; i++) if (sum(count(50)) !== 1225) say('sum', i);

// One loop, many sorts of iterators; and one generator in several loops.
const sorts = [() => count(9), () => [1, 2, 3], () => new Set([4, 5]), () => 'abc', () => new Map([[1, 2]]).keys(), () => [7, 8].values(), () => ({ i: 0, [Symbol.iterator]() { return this; }, next() { return { value: this.i, done: this.i++ > 4 }; } }), () => (function* () { yield* count(3); yield* [9]; return 99; })(), () => (function* () {})()];
for (let i = 0; i < 90; i++) { const s = sum(sorts[i % 9]()); if (i < 9) say(i, s); else if (sum(sorts[i % 9]()) !== s) say('sort', i, s); }
const shared = count(1000); let a = 0, b = 0; for (const x of shared) { a += x; if (x === 100) break; } for (const x of shared) b += x; say(a, b, shared.next());
const twice = count(40); let t = ''; for (const x of twice) { t += x; const r = twice.next(); t += ':' + r.value + ','; } say(t);

// Many registers, an odd and an even number, arguments, `arguments`, `this`, closures, new.target.
function* many(a, b, c) { let d = a + 1, e = b + 1, f = c + 1, g = d * e, h = e * f, i = f * g, j = [g, h], k = { i }, l = 'l' + j, m = l + k.i, n = m.length, o = n + 1; for (let p = 0; p < 6; p++) { yield d + e * p; d += o; yield [f, g, h, i, j, k, l, m, n, p].join(); [e, f] = [f, e]; } return this; }
function* odd(a) { const x = a; yield x; yield x + 1; yield x; yield x; }
function* args() { for (let i = 0; i < arguments.length; i++) { yield arguments[i]; arguments[0]++; } yield arguments[0]; }
function* wide() { const v = Array.from({ length: 5 }, (_, i) => i); let [a, b, c, d, e] = v, f = a + b, g = b + c, h = c + d, i = d + e, j = f + g, k = g + h, l = h + i, m = j + k, n = k + l, o = m + n, p = o + a, q = p + b, r = q + c, s = r + d, u = s + e, w = u + f, x = w + g, y = x + h, z = y + i; for (let n1 = 0; n1 < 5; n1++) { yield [a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p, q, r, s, u, w, x, y, z, n1].join('.'); a++; z--; } }
const o = { k: 5, *m() { yield this.k; const f = () => this.k; yield f() + 1; } };
for (let i = 0; i < 40; i++) { const r = [[...many.call(o, 1, 2, 3)].join('|'), [...odd(i % 2)], [...args(1, 2, 3)], [...wide()].join('|'), [...o.m()]]; let s = 0; for (const x of many(1, 2, 3)) s += String(x).length; for (const x of odd(3)) s += x; for (const x of args(5, 6, 7)) s += x; for (const x of wide()) s += x.length; for (const x of o.m()) s += x; r.push(s); r[1] = 0; const v = JSON.stringify(r); if (i === 0) say(v); else if (v !== out.at(-1)) { say('registers', i, v); break; } }

// Leaving early, exceptions on both sides, return and throw from outside, values sent in.
const log = []; function* guarded(n) { try { for (let i = 0; i < n; i++) { const got = yield i; if (got) log.push('got ' + got); if (i === 30) throw new Error('inside'); } } catch (e) { log.push(e.message); yield 'caught'; } finally { log.push('finally'); } }
for (let i = 0; i < 25; i++) {
  log.length = 0; let s = 0; for (const x of guarded(10)) { s += x; if (x === 7) break; } try { for (const x of guarded(9)) if (x === 5) throw new RangeError('outside'); } catch (e) { log.push(e.name); }
  for (const x of guarded(40)) s += typeof x === 'number' ? x : 1000; const g = guarded(5); g.next(); g.next('a'); for (const x of g) { s += x; if (x === 3) log.push(JSON.stringify([g.throw(new Error('thrown')), g.next()])); } const h = guarded(3); h.next(); log.push(JSON.stringify(h.return(5)));
  const v = s + log.join(); if (i === 0) say(v); else if (v !== out.at(-1)) { say('early', i, v); break; }
}
let running; function* self() { yield 1; try { running.next(); } catch (e) { yield e.name; } try { for (const x of running) ; } catch (e) { yield e.name; } } for (let i = 0; i < 20; i++) { running = self(); const v = []; for (const x of running) v.push(x); if (i === 0) say(v); else if (v.join() !== '1,TypeError,TypeError') { say('self', i, v); break; } }

// `next` replaced, on the prototype and on one generator; loops inside loops; generators that call others.
const P = Object.getPrototypeOf(Object.getPrototypeOf(count(1))), next = P.next;
for (let i = 0; i < 60; i++) { if (i === 40) P.next = function (v) { const r = next.call(this, v); return r.done ? r : { value: r.value * 2, done: false }; }; if (i === 50) P.next = next; const g = count(10); if (i === 55) g.next = () => ({ done: true }); const s = sum(g), want = i === 55 ? 0 : i >= 40 && i < 50 ? 90 : 45; if (s !== want) { say('next', i, s); break; } }
function* pairs(n) { for (const a of count(n)) for (const b of count(a)) yield a * b; } function* deep(k) { if (k) { yield k; for (const x of deep(k - 1)) yield x; } } for (let i = 0; i < 20; i++) if (sum(pairs(12)) !== 1925 || sum(deep(20)) !== 210) { say('nested', sum(pairs(12)), sum(deep(20))); break; }

// Kept half way while the collector runs, and a frame that is popped by something else than its own yield.
const kept = Array.from({ length: 60 }, (_, i) => { const g = (function* (o) { let s = 'x' + i; for (;;) { yield o.v + s.length; s += i; o = { v: o.v + 1 }; } })({ v: i }); g.next(); return g; });
let total = 0; const open = g => ({ [Symbol.iterator]: () => ({ next: () => g.next() }) });
for (let r = 0; r < 40; r++) { for (const g of kept) { for (const x of open(g)) { total += x; break; } } [].concat(Array.from({ length: 50 }, () => ({ r }))); } say(total, kept[3].next());
function* zip(...gs) { for (;;) { let s = 0; for (const g of gs) { const r = g.next(); if (r.done) return; s += r.value; } yield s; } } for (let i = 0; i < 20; i++) { let s = 0; for (const x of zip(count(50), kept[i], count(60))) { s += x; [].concat([{ x }]); } if (i < 3) say('zip', s); }
function* late() { for (let i = 0; ; i++) yield () => i; } let fs = []; for (const f of late()) if (fs.push(f) === 50) break; say(fs.reduce((s, f) => s + f(), 0));
(typeof print === 'function' ? print : console.log)(out.join('\n'));
