// The interpreter has the same tables, so agreeing with it proves nothing here: each answer is compared with the right one.
const expect = (got, right) => { print(got); if (got !== right) throw new Error(`${right} is right`); };
// A place that has seen many shapes asks the runtime's shared table. Strings have one shape, but each realm its own String.prototype.
const body = tag => `
  String.prototype.zz = '${tag}'; String.prototype.only${tag} = 1;
  const read = o => o.zz, other = o => o.onlyA;
  const many = []; for (let i = 0; i < 100; i++) { const o = {}; o['p' + i] = i; o.zz = i; many.push(o); }
  globalThis.train = () => { let n = 0; for (let k = 0; k < 40; k++) for (const o of many) { read(o); other(o); n++; } return n; };
  globalThis.ask = () => { train(); let r = ''; for (let i = 0; i < 300; i++) r = read('some text' + i) + ',' + other('some text' + i); return r; };`;
(0, eval)(body('A'));
const realm = new ShadowRealm();
realm.evaluate('(0, eval)(' + JSON.stringify(body('B')) + '); 1');
const B = realm.evaluate('ask');
const out = [];
for (let i = 0; i < 4; i++) out.push(ask(), B());
expect(out.join(' | '), Array(4).fill('A,1 | B,undefined').join(' | '));
// Methods of strings, of a realm that is made when the table already knows those of the first, in both orders.
String.prototype.own = function () { return 'A' + this.length; };
const call = s => s.own(), length = s => s.length, wide = []; for (let i = 0; i < 100; i++) wide.push({ ['q' + i]: 1, own() { return i; }, length: i });
const teach = () => { for (let k = 0; k < 20; k++) for (const o of wide) { call(o); length(o); } let r; for (let i = 0; i < 300; i++) r = call('abc') + length('four'); return r; };
const results = [teach()];
for (const tag of ['B', 'C', 'D']) {
  const next = new ShadowRealm();
  results.push(next.evaluate(`String.prototype.own = function () { return '${tag}' + this.length; };
    const call = s => s.own(), length = s => s.length, wide = []; for (let i = 0; i < 100; i++) wide.push({ ['q' + i]: 1, own() { return i; }, length: i });
    globalThis.teach = () => { for (let k = 0; k < 20; k++) for (const o of wide) { call(o); length(o); } let r; for (let i = 0; i < 300; i++) r = call('abc') + length('four'); return r; }; teach()`), teach(), next.evaluate('teach()'));
}
expect(results.join(), 'A34,B34,A34,B34,C34,A34,C34,D34,A34,D34');
// What decides how arrays iterate counts in every realm, whoever keeps it alive.
expect(new ShadowRealm().evaluate(`Array.prototype[Symbol.iterator] = function* () { yield 42; }; [...[1, 2]].join()`), '42');
expect(new ShadowRealm().evaluate(`Object.getPrototypeOf([][Symbol.iterator]()).next = function () { return { done: false, value: 7 }; }; const [a] = [1, 2]; String(a)`), '7');
