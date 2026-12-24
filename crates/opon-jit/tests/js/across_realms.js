// Code of one realm that calls functions of others, which only the runner can make (`newRealm`). What runs in which realm must not depend on
// the tier, nor on the interpreter being right: every answer is compared with the one written here.
const expect = (name, got, right) => { print(name, got); if (String(got) !== String(right)) throw new Error(`${name}: ${right} is right`); };
var who = 'A';
const B = newRealm(), C = newRealm();
for (const [name, realm] of [['B', B], ['C', C]]) realm.eval(`var who = '${name}';
  var id = function (x) { 'use strict'; return x; };
  var through = function (k, x) { 'use strict'; return k(x); };
  var into = function (x) { 'use strict'; return own(x); }, own = x => x + (who === '${name}' ? 0 : NaN);
  var fail = function (x) { return null.x; };
  var gen = function* (x) { yield x; return who; };
  var later = async function (x) { return [x]; };
  var bound = id.bind(null);`);
const ROUNDS = 260, plain = Array.prototype;
const same = x => x;
// The callee is known where it is called. A long one is called, a short one is built in place.
const long = 'n = (n + 3) | 0; '.repeat(200);
// What `tail` does last, and what is in `k` in turn.
function test(name, tail, ks, right = 0) {
  for (const body of [long, '']) {
    const wrong = (0, eval)(`(function (ks, plain, ROUNDS) {
      function g(k, x) { 'use strict'; let n = 0; ${body} ${tail} }
      function f(k, x) { 'use strict'; const v = g(k, x); const made = [v], seen = who; return seen !== 'A' || Object.getPrototypeOf(made) !== plain; }
      // The frame that is left early: a sum that is suddenly one of texts.
      function leaves(k, x, by) { 'use strict'; let v = g(k, x), n = 1; n = n + by; const seen = who, made = [n]; return seen !== 'A' || Object.getPrototypeOf(made) !== plain; }
      function outer(k, x) { 'use strict'; return f(k, x) || f(k, x); }
      let wrong = 0;
      for (let i = 0; i < ROUNDS; i++) {
        const k = ks[i % ks.length];
        if (outer(k, i)) wrong++;
        if (leaves(k, i, i % 90 === 89 ? 'text' : i)) wrong++;
      }
      return wrong;
    })`)(ks, plain, ROUNDS);
    expect(name + (body ? ', long' : ', short'), wrong, right);
  }
}
const inOne = [same, B.id, B.into], mixed = [B.id, same, C.into, B.bound];
test('tail', 'return k(x);', inOne);
test('one realm only', 'return k(x);', [B.into]);
test('many', 'return k(x);', mixed);
// Back into the first realm, and on into a third.
globalThis.back = function (x) { 'use strict'; return [x, who]; };
test('back', 'return k(back, x);', [B.through, C.through]);
globalThis.third = function (x) { 'use strict'; return B.through(C.into, x); };
test('third', 'return k(third, x);', [B.through, C.through]);
for (const [name, tail] of [['call', 'return k.call(null, x);'], ['apply', 'return k.apply(null, [x]);'], ['spread', 'return k(...[x]);'],
  ['Reflect.apply', 'return Reflect.apply(k, null, [x]);']]) test(name, tail, mixed);
test('proxy', 'return k(x);', [new Proxy(B.id, {}), new B.Proxy(same, {}), new B.Proxy(C.id, {}), B.id]);
test('constructor', 'return new k(x);', [B.Array, C.Object, Array]);
test('native', 'return k(x);', [B.String, C.Array, B.Object, String]);
// Exceptions on their way through such frames, caught above and in the callee's own caller.
test('throws', 'try { return k(x); } catch (e) { return k(x, e); }', [B.id, C.into]);
{
  function g(k, x) { 'use strict'; return k(x); }
  function f(k, x) { 'use strict'; let v; try { v = g(k, x); } catch (e) { v = e; } const made = [v], seen = who; return [seen, Object.getPrototypeOf(made) === plain, v]; }
  let wrong = 0;
  for (let i = 0; i < ROUNDS; i++) {
    const k = i % 3 ? B.fail : B.id, [seen, fine, v] = f(k, i);
    if (seen !== 'A' || !fine || (i % 3 ? !(v instanceof B.TypeError) : v !== i)) wrong++;
  }
  expect('caught', wrong, 0);
}
// Frames that stop: what is called starts a coroutine of its realm, and the caller goes on in its own.
{
  function start(k, x) { 'use strict'; return k(x); }
  function f(k, x) { 'use strict'; const v = start(k, x); const made = [v], seen = who; return seen === 'A' && Object.getPrototypeOf(made) === plain && v; }
  function* resumed(k, x) { 'use strict'; const v = start(k, x); yield [v, who]; return start(k, v); }
  let wrong = 0;
  for (let i = 0; i < ROUNDS; i++) {
    const R = i % 2 ? B : C, it = f(R.gen, i);
    if (!it || it.next().value !== i || it.next().value !== R.who) wrong++;
    if (!(f(R.later, i) instanceof R.Promise)) wrong++;
    let last; for (const v of resumed(R.into, i)) last = v;
    if (last[0] !== i || last[1] !== 'A' || Object.getPrototypeOf(last) !== plain) wrong++;
    if (who !== 'A') wrong++;
  }
  expect('coroutines', wrong, 0);
}
// Callbacks and getters that end in such a call.
{
  const callback = function (x) { 'use strict'; return B.into(x); };
  const o = { get far() { 'use strict'; return C.into(7); } };
  function f(list) { 'use strict'; let n = 0; list.forEach(callback); const a = who, l = list.map(callback); n = o.far; const b = who; return a + b + n + (Object.getPrototypeOf(l) === plain); }
  let wrong = 0;
  for (let i = 0; i < ROUNDS; i++) if (f([1, 2, i]) !== 'AA7true') wrong++;
  expect('callbacks', wrong, 0);
}
// `ArraySpeciesCreate` makes an array of the realm that the method is of.
{
  plain.farMap = B.Array.prototype.map; plain.farFilter = B.Array.prototype.filter;
  const add = x => x + 1, list = [1, 2, 3], far = B.Array.prototype;
  const ways = [a => a.farMap(add), a => a.farFilter(add), a => { 'use strict'; return a.farMap(add); }, a => plain.map.call(a, add)];
  const wrong = ways.map(way => { let n = 0; for (let i = 0; i < ROUNDS; i++) { const l = way(list); if (l.length !== 3 || Object.getPrototypeOf(l) !== far) n++; } return n; });
  expect('species', wrong.join(), `0,0,0,${ROUNDS}`);
  delete plain.farMap; delete plain.farFilter;
}
// What strings, numbers and other primitives have, by one piece of code for each realm that has seen many shapes.
{
  const text = `(function (tag) {
    for (const K of [String, Number, Boolean, Symbol, BigInt]) K.prototype.own = tag + K.name;
    const many = []; for (let i = 0; i < 60; i++) many.push({ ['p' + i]: 1, own: i });
    const read = o => o.own, values = ['text', 1, 1.5, true, Symbol(), 5n];
    return () => { for (const o of many) read(o); return values.map(read).join(); };
  })`;
  const ask = [['A', globalThis], ['B', B], ['C', C]].map(([tag, realm]) => realm.eval(text)(tag));
  const right = ['A', 'B', 'C'].map(t => ['String', 'Number', 'Number', 'Boolean', 'Symbol', 'BigInt'].map(k => t + k).join());
  let wrong = 0;
  for (let i = 0; i < 40; i++) ask.forEach((f, n) => { if (f() !== right[n]) wrong++; });
  expect('primitives', wrong, 0);
}
// What decides how arrays iterate counts in every realm, whoever keeps it alive. Last, as it is for the whole runtime.
expect('iteration', B.eval(`Array.prototype[Symbol.iterator] = function* () { yield 42; }; [...[1, 2]].join()`), 42);
expect('next', C.eval(`Object.getPrototypeOf([][Symbol.iterator]()).next = function () { return { done: false, value: 7 }; }; const [first] = [1, 2]; first`), 7);
