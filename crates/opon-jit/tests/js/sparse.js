// Integer keys in a vector, in a map, and on the way from one to the other.
const say = typeof print === 'function' ? print : console.log;
const show = o => Object.keys(o).slice(0, 12).join() + ' #' + Object.keys(o).length + (Array.isArray(o) ? ' len ' + o.length : '');
function fill(o, n, step, start = 0) { for (let i = 0; i < n; i++) o[start + i * step] = i; return o; }
function total(o) { let s = 0; for (const k in o) s += o[k] * (Number(k) % 7 + 1); return s; }
for (let round = 0; round < 3; round++) {
  for (const step of [1, 3, 10, 11, 64, 1000, 1025, 65536]) say(step, show(fill([], 100, step)), total(fill([], 100, step)), total(fill({}, 100, step)));
  { const a = []; for (let i = 5000; i >= 0; i--) a[i] = i; let ok = 0; for (let i = 0; i <= 5000; i++) ok += a[i] === i; say('backwards', ok, a.length, show(a)); }
  { const a = []; for (let i = 0; i < 3000; i++) a[i * 7919 % 3001] = i; say('mixed', show(a), a.indexOf(17), a[7919 * 17 % 3001], total(a)); }
  { const a = new Array(100000); a[99999] = 1; a[5] = 2; a[50000] = 3; say('foreseen', show(a), a[7], a[99998], 6 in a, 5 in a); }
  { const a = [1, 2, 3]; a[4294967294] = 'last'; a[4294967295] = 'no index'; a[1e9] = 5; say('far', show(a), a.length, a[4294967294], a['4294967294'], a['1000000000']); a.length = 2; say(show(a), a.length, a[4294967295]); }
}
{ // Removing, putting back, tables used as stacks and queues.
  const o = {}; for (let i = 0; i < 400; i++) o[i * 5000] = i;
  for (let i = 0; i < 400; i += 3) delete o[i * 5000];
  for (let i = 0; i < 100; i += 3) o[i * 5000] = -i;
  say(show(o), total(o), 0 in o, 15000 in o, o[1995000], 1995000 in o);
  for (const k in o) if (k % 10000) delete o[k];
  say(show(o), total(o));
  const q = {}; let sum = 0; for (let i = 0; i < 5000; i++) { q[i * 3000] = i; if (i >= 20) { sum += q[(i - 20) * 3000]; delete q[(i - 20) * 3000]; } } say(show(q), sum);
  const s = {}; for (let i = 0; i < 3000; i++) { s[i * 3000] = i; s[i * 3000 + 1] = i; delete s[i * 3000 + 1]; } say(show(s), total(s));
}
{ // What only a map can say, and keeps saying.
  const a = fill([], 50, 2000);
  Object.defineProperty(a, 4000, { get() { return 'got ' + this.length; }, enumerable: true, configurable: true });
  Object.defineProperty(a, 6000, { value: 'fixed', enumerable: false });
  a[4000] = 1; a[6000] = 2; say(a[4000], a['4000'], a[6000], show(a));
  try { (function () { 'use strict'; a[6000] = 3; })(); } catch (e) { say(e.name); }
  for (let i = 0; i < 100000; i++) if (i % 2000) a[i] = i; // would fit a vector now, but for those
  say(a[4000], a[6000], a[99999], show(a), Object.getOwnPropertyDescriptor(a, 6000).writable);
  try { (function () { 'use strict'; a.length = 100; })(); } catch (e) { say(e.name); } say(a.length, a[6000]);
  const f = Object.freeze(fill([], 20, 3000)); f[3000] = 'x'; f[1] = 'y'; say(f[3000], f[1], f.length);
  const g = Object.preventExtensions(fill([], 20, 3000)); g[3000] = 'x'; g[1] = 'y'; say(g[3000], g[1], g.length);
  const h = fill([], 20, 3000); Object.defineProperty(h, 'length', { writable: false }); h[99999] = 1; h[1] = 'in'; say(h.length, h[99999], h[1]);
}
{ // Holes that a prototype fills.
  const a = fill([], 30, 3000), p = Object.create(Array.prototype);
  say(a[1], a['1']); p[1] = 'inherited'; Object.defineProperty(p, 2, { set(v) { say('setter', v); }, get() { return 'getter'; } });
  Object.setPrototypeOf(a, p); a[2] = 5; say(a[1], a['1'], a[2], a['2'], Object.hasOwn(a, 2), a.length);
  const o = Object.create({ 7: 'seven', set 8(v) { say('eight', v); } }); o[8] = 1; o['8'] = 2; o[9] = 9; say(o[7], o['7'], o[8], Object.keys(o).join());
}
{ // Methods that skip holes, and callbacks that change what they walk over.
  const a = fill([], 40, 5000), seen = [];
  a.forEach((v, i) => { seen.push(i); if (i === 5000) { delete a[10000]; a[12000] = 'new'; a[2500] = 'too late'; } if (i === 100000) a.length = 150001; });
  say(seen.join(), a.length); say(a.lastIndexOf(30), a.indexOf(3), a.reduceRight((x, v) => x + ',' + v).slice(0, 60)); a.reverse(); say(show(a), a[150000], a[145000]);
  say(a.filter(v => v > 20).join(), a.findLast(v => v), a.slice(100, 60000).length, show(a.map(v => v + 1)));
  const c = a.concat([1, 2]); say(show(c), c.length); c.sort(); say(show(c), c[0], c[1]); say(JSON.stringify(Object.entries(fill([], 5, 9999))));
  c.push(1); c.unshift(2); say(c.length, c.pop(), c.shift(), show(c.splice(0, 5)));
}
(function () { arguments[5000] = 1; arguments[0] = 'a'; say(show(arguments), arguments[5000], arguments.length); })(1, 2);
