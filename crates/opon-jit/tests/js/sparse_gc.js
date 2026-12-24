// The steps of sparse.js that allocate, few enough of them for a collection at every other allocation.
const say = typeof print === 'function' ? print : console.log;
const show = o => Object.keys(o).join() + (Array.isArray(o) ? ' len ' + o.length : ''), v = i => ({ i }), sum = o => { let s = 0; for (const k in o) s += o[k].i * (k % 7 + 1); return s; };
for (const step of [1, 11, 1000, 1025]) { const a = [], o = {}; for (let i = 0; i < 30; i++) { a[i * step] = v(i); o[i * step] = v(i); } say(show(a), sum(a), sum(o)); }
{ const a = []; for (let i = 1200; i >= 1100; i--) a[i] = v(i); for (let i = 0; i < 40; i++) a[1099 - i * 27] = v(i); say(show(a), sum(a)); }
{ const a = []; a[1500] = v(1); for (let i = 0; i < 1400; i++) a[i] = i & 1 ? i : 'x' + i % 9; let h = 0; for (let i = 0; i <= 1500; i++) h = h * 31 + String(a[i]).length | 0; say('dense again', h, a.length, a[1500].i); }
{ const o = {}; for (let i = 0; i < 60; i++) o[i * 5000] = v(i); for (let i = 0; i < 60; i += 3) delete o[i * 5000]; for (let i = 0; i < 30; i += 3) o[i * 5000 + 1] = v(-i); say(show(o), sum(o)); for (const k in o) if (k % 10000) delete o[k]; say(show(o), sum(o)); }
{ const q = {}; let s = 0; for (let i = 0; i < 150; i++) { q[i * 3000] = v(i); if (i >= 12) { s += q[(i - 12) * 3000].i; delete q[(i - 12) * 3000]; } } say(show(q), s); }
{ const a = []; for (let i = 0; i < 20; i++) a[i * 3000] = v(i); Object.defineProperty(a, 6000, { get() { return v(100); }, set() { }, configurable: true, enumerable: true }); a.reverse(); say(show(a), sum(a)); const c = a.concat([v(1)]).slice(5); say(show(c), show(c.filter(x => x.i & 1)), show(a.map(x => x.i)), JSON.stringify(Object.entries(c).slice(0, 3))); a.length = 9000; say(show(a)); }
{ const d = {}; for (let i = 0; i < 120; i++) { d['w' + i % 50] = v(i); if (i > 20) delete d['w' + (i - 20) % 50]; } say(show(d), Object.values(d).map(x => x.i).join()); const l = { a: v(1), b: v(2) }; delete l.b; l.c = v(3); say(JSON.stringify(l)); }
{ let b = 1n, h = 0n; for (let i = 1n; i < 60n; i++) { b *= i; h = BigInt.asUintN(64, h * 31n + b); } say(b, h, -b / 7n, b.toString(16).length); }
