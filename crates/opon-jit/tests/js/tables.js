// Objects used as tables: names that come and go, at sites that see many shapes and keys.
const say = typeof print === 'function' ? print : console.log;
const names = Array.from({ length: 300 }, (_, i) => 'w' + i * 7 % 300);
for (let round = 0; round < 4; round++) {
  const d = {}; for (let i = 0; i < 300; i++) { d[names[i]] = i; if (i > 40) delete d[names[i - 40]]; } say(Object.keys(d).join(), JSON.stringify(d).length);
  for (let i = 0; i < 300; i++) { d['x' + i] = i; delete d['x' + (i - 1)]; } say(Object.keys(d).length, d.x299, d.x298, 'x298' in d);
  for (const k of Object.keys(d)) if (k !== 'x299') delete d[k]; d.again = 1; say(JSON.stringify(d));
  // The last property goes: the object is as it was before.
  const o = { a: 1, b: 2, c: 3 }; delete o.c; say(JSON.stringify(o), 'c' in o, o.c); o.d = 4; o.c = 5; delete o.a; delete o.c; o.a = 6; say(JSON.stringify(o));
  const long = {}; for (let i = 0; i < 20; i++) long['p' + i] = i; for (let i = 19; i > 3; i--) delete long['p' + i]; for (let i = 0; i < 9; i++) long['q' + i] = i; say(JSON.stringify(long));
  const sealed = Object.preventExtensions({ a: 1, b: 2 }); delete sealed.b; sealed.b = 3; sealed.n = 1; say(JSON.stringify(sealed), Object.isExtensible(sealed));
  const frozen = Object.freeze({ a: 1, b: 2 }); say(delete frozen.b, JSON.stringify(frozen));
  const p = { m: 'proto', last: 'proto too' }, q = Object.create(p); let r = ''; for (let i = 0; i < 6; i++) { r += q.m + q.last + ';'; if (i === 2) delete p.last; if (i === 4) p.last = 'back'; } say(r);
  const g = { x: 1, get y() { return this.x; } }; delete g.y; g.y = 7; say(g.y, Object.getOwnPropertyDescriptor(g, 'y').writable);
  class A { #p = 1; b = 2; has(o) { return #p in o; } } const a = new A; delete a.b; say(a.has(a), JSON.stringify(a)); a.b = 3; say(a.has(a), a.b);
}
{ // One site, many shapes: own, far away, inherited, missing, computed; then everything changes.
  const many = Array.from({ length: 60 }, (_, i) => { const o = i % 3 === 0 ? Object.create({ kind: 'P' + i, tail: -1 }) : {}; for (let k = 0; k < i % 9 + 1; k++) o['f' + i + '_' + k] = k; if (i % 3) o.kind = i; if (i % 4) o.tail = i; return o; });
  const K = Symbol('k'), get = o => o.kind + '/' + o.tail + '/' + o.nothing, put = (o, v) => { o.tail = v; }, at = (o, k) => o[k], to = (o, k, v) => { o[k] = v; };
  for (let r = 0; r < 12; r++) {
    let s = ''; for (const o of many) s += get(o); say(s.length, s.slice(0, 80));
    for (const [i, o] of many.entries()) { put(o, r + i); to(o, i & 1 ? 'tail' : K, r); } let t = 0; for (const o of many) t += at(o, 'tail') + (at(o, K) || 0) + (at(o, 'nothing') === undefined); say(t);
    if (r === 4) Object.getPrototypeOf(many[0]).kind = 'changed'; if (r === 5) delete Object.getPrototypeOf(many[3]).kind; if (r === 6) Object.prototype.nothing = 'something';
    if (r === 7) delete Object.prototype.nothing; if (r === 8) Object.defineProperty(many[7], 'tail', { get() { return 'g'; }, set(v) { this.got = v; } }); if (r === 9) Object.freeze(many[8]); if (r === 10) delete many[11].kind;
  }
  const len = x => x.length; let l = ''; for (let i = 0; i < 700; i++) { const o = i % 5 === 0 ? 'text' : i % 5 === 1 ? [1, 2, 3] : i % 5 === 2 ? new Uint8Array(i % 9) : i % 5 === 3 ? { length: 'own' } : many[i % 60]; if (i > 680) l += len(o) + ','; else len(o); } say(l);
}
{ // `instanceof`: every way to change the answer.
  class B { } class C extends B { } function F() { } const c = new C, f = new F, is = (v, t) => v instanceof t; let s = '';
  for (let i = 0; i < 30; i++) { s += +is(c, B) + +is(c, C) + +is(f, F) + +is(f, B) + +is(1, B) + +is(null, F); if (i === 9) F.prototype = {}; if (i === 14) Object.setPrototypeOf(C.prototype, F.prototype); if (i === 19) Object.defineProperty(B, Symbol.hasInstance, { value: v => v === 1, configurable: true }); if (i === 24) delete B[Symbol.hasInstance]; }
  say(s); say(is(f, F.bind(null)), is([], Array), is(new Proxy(c, {}), C), is(Object.create(null), Object));
  for (const bad of [1, {}, () => 1]) try { say(is(c, bad)); } catch (e) { say(e.name); }
}
{ // The legacy `f.arguments` of a function that never mentions it: no more than that it is there, as machine code does not keep the values.
  const key = ['argu', 'ments'].join(''), peek = f => { const a = f[key]; return a && typeof a; };
  function two(a, b) { a = a + 1; return inner(two); } function none() { return inner(none); } const inner = f => peek(f); let r = '';
  for (let i = 0; i < 300; i++) r = [two(i, 5), none(), [7, 8].map(two).join('|'), two.call(null, 1, 2)].join(' '); say(r, peek(two));
}
