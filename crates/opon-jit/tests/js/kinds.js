// Objects of every kind that have the same prototype and the same properties of their own. Code that has only seen one kind is then given the
// others: what it knows of a shape must not tell it that something is an array, has a `length` or asks no traps. A wrong read would show
// foreign memory, a wrong write would change it.
const say = typeof print === 'function' ? print : console.log;
let log = 0;
const TRAPS = { get: (t, k) => { log++; return 'trap ' + String(k); }, has: () => { log++; return true; }, set: () => { log++; return true; },
  getOwnPropertyDescriptor: (t, k) => { log++; return { value: 1, configurable: true, writable: true, enumerable: true }; } };
const KINDS = {
  plain: () => ({}), array: () => [1, 2, 3], none: () => [], sparse: () => { const a = [1]; a[5000] = 2; return a; }, map: () => new Map([[1, 2]]), set: () => new Set([1]), date: () => new Date(5), regexp: () => /x/g,
  u8: () => new Uint8Array(4).fill(7), f64: () => new Float64Array(3).fill(1.5), buffer: () => new ArrayBuffer(8), view: () => new DataView(new ArrayBuffer(4)), number: () => Object(5), string: () => Object('abc'),
  symbol: () => Object(Symbol.iterator), bigint: () => Object(5n), error: () => new Error('e'), fn: () => function (a, b) {}, arrow: () => a => a, method: () => ({ m(a) {} }).m, native: () => { let f; new Promise(r => { f = r; }); return f; }, bound: () => function (a) {}.bind(null),
  made: () => { const f = function (a, b, c) {}; f.length; return f; }, bare: () => { const f = () => 1; delete f.length; delete f.name; return f; }, args: () => function () { return arguments; }(1, 2), mapped: () => Function('a', 'return arguments')(1, 2),
  promise: () => Promise.resolve(1), weak: () => new WeakMap, generator: () => function* () {}(), iterator: () => [1][Symbol.iterator](), boolean: () => Object(true),
  proxy: () => new Proxy({ length: 77 }, TRAPS), callable: () => new Proxy(() => 1, TRAPS),
};
const guard = f => { try { return f(); } catch (e) { return e.constructor.name; } };
const OPS = {
  length: o => o.length, zero: o => o[0], one: o => o[1], x: o => o.x, tag: o => o.tag, seen: o => o.seen, name: o => o.name, last: o => o.lastIndex, message: o => o.message, size: o => o.size,
  has: o => ('length' in o) + ',' + ('x' in o), own: o => Object.hasOwn(o, 'length') + ',' + hasOwn.call(o, 'x'), type: o => typeof o, keyed: o => { let s = ''; for (const k of ['length', 'x', 'tag']) s += o[k]; return s; },
  is: o => (o instanceof Array) + ',' + (o instanceof Function), array: o => Array.isArray(o), keys: o => guard(() => Object.keys(o).join()), truth: o => o ? 1 : 0,
  setX: o => guard(() => { o.x = 9; return o.x; }), setLength: o => guard(() => { o.length = 1; return o.length + ',' + o[1]; }), grow: o => guard(() => { o.length = 6; return o.length; }), setZero: o => guard(() => { o[0] = 42; return o[0]; }),
  append: o => guard(() => { o[3] = 'three'; return o[3] + ',' + o.length; }), setName: o => guard(() => { 'use strict'; o.name = 'n'; return o.name; }), define: o => guard(() => { Object.defineProperty(o, 'd', { value: 4 }); return o.d; }), remove: o => guard(() => delete o.length),
  push: o => guard(() => push.call(o, 8) + ',' + o.length), pop: o => guard(() => pop.call(o) + ',' + o.length), at: o => guard(() => at.call(o, -1)), each: o => guard(() => { let s = 0; forEach.call(o, v => { s += v; }); return s; }), map2: o => guard(() => map.call([1], v => o.length).join()),
  index: o => guard(() => indexOf.call(o, 2)), join: o => guard(() => join.call(o, '-')), slice: o => guard(() => slice.call(o, 0, 2).length), spread: o => guard(() => [...o].length), forOf: o => guard(() => { let n = 0; for (const v of o) n++; return n; }), args: o => guard(() => count.apply(null, o)),
  destruct: o => guard(() => { const [a, b] = o; return a + ',' + b; }), rest: o => guard(() => Object.keys({ ...o }).length), json: o => guard(() => JSON.stringify(o)), call: o => guard(() => o(1)), test: o => guard(() => test.call(o, 'x')), mapSize: o => guard(() => size.call(o)), get: o => guard(() => get.call(o, 1)),
};
const { hasOwnProperty: hasOwn } = Object.prototype, { push, pop, at, forEach, map, indexOf, join, slice } = Array.prototype, { test } = RegExp.prototype, { get } = Map.prototype, size = Object.getOwnPropertyDescriptor(Map.prototype, 'size').get;
const count = function () { return arguments.length; };
const P = { tag: 'P', get seen() { return typeof this; } };
const PROTOS = { null: null, P, Array: Array.prototype, Object: Object.prototype, Function: Function.prototype };
// What is done to an object besides: the same for all, so that they would share a shape again.
const AFTER = { nothing: o => o, own: o => { try { o.p1 = 1; o.p2 = 2; } catch {} return o; }, deleted: o => { o.p1 = 1; o.p2 = 2; delete o.p1; return o; }, sealed: o => { try { return Object.seal(o); } catch { return o; } }, frozen: o => { try { return Object.freeze(o); } catch { return o; } } };
const show = v => typeof v === 'function' ? 'fn' : typeof v === 'object' && v ? 'object' : String(v);
let total = 0;
function round(protoName, afterName, opNames, kinds, trained, rounds) {
  const proto = PROTOS[protoName], after = AFTER[afterName], make = k => after(Object.setPrototypeOf(KINDS[k](), proto));
  for (const op of opNames) {
    // The answers must not depend on what the function was trained with.
    let want = null;
    for (const first of trained) {
      const f = (0, eval)(`(${OPS[op]})`), few = [make(first), make(first)];
      for (let i = 0; i < rounds; i++) f(/^(set|gr|ap|de|re|pu|po)/.test(op) ? make(first) : few[i & 1]);
      // Cells next to each other: a write that misses would end up in one of them.
      let line = '';
      for (const k of kinds) { const before = [7, 8, 9], o = make(k), behind = [10, 11, 12]; log = 0; const r = guard(() => show(f(o))); line += ` ${k}=${r}${log ? '!' + log : ''}`; total++; if (before.join() !== '7,8,9' || behind.join() !== '10,11,12') say('OVERWRITTEN', op, first, k); }
      if (want === null) { want = line; if (kinds.length > 20) say(`${protoName} ${afterName} ${op}:${line}`); }
      else if (line !== want) say(`DIFFERENT after ${first}: ${protoName} ${afterName} ${op}:${line}`);
    }
  }
}
Object.assign(globalThis, { hasOwn, push, pop, at, forEach, map, indexOf, join, slice, test, get, size, count, guard });
const all = Object.keys(KINDS), ops = Object.keys(OPS);
round('null', 'nothing', ops, all, ['map', 'array'], 60);
round('Array', 'nothing', ops, all, ['array', 'map'], 60);
round('P', 'own', ['length', 'zero', 'x', 'setX', 'setLength', 'setZero', 'has', 'own', 'push'], all, ['map', 'array', 'fn', 'string'], 60);
round('Function', 'nothing', ['length', 'name', 'setLength', 'own', 'call'], all, ['map', 'fn', 'made', 'bare', 'bound'], 60);
round('Object', 'deleted', ['length', 'setZero', 'x', 'name'], ['plain', 'array', 'map', 'string', 'made', 'proxy'], ['map', 'array', 'plain'], 40);
for (const a of ['sealed', 'frozen']) round('P', a, ['length', 'setX', 'setLength', 'own', 'push'], ['plain', 'array', 'map', 'string', 'fn', 'date'], ['map', 'array', 'fn'], 40);

// The prototype changes between training and use, and back.
{ const len = o => o.length, put = (o, v) => { o.length = v; return o.length; }, a = [1, 2, 3], m = new Map, own = Array.prototype, out = [];
  for (let r = 0; r < 6; r++) {
    for (let i = 0; i < 400; i++) len(a); Object.setPrototypeOf(m, own); out.push(len(m), guard(() => put(m, 5)), len(m)); delete m.length; Object.setPrototypeOf(a, null); out.push(len(a)); Object.setPrototypeOf(m, null); out.push(len(m)); Object.setPrototypeOf(a, own); out.push(len(a), put(a, 3));
  } say(out.join()); }
// Instances of classes that extend built-ins, given the prototypes of each other.
{ class A extends Array {} class M extends Map {} class F extends Function {} class S extends String {} const len = o => o.length, first = o => o[0], fresh = [() => new A(1, 2, 3), () => new M([[1, 2]]), () => new F('a', 'b', ''), () => new S('hello')], out = [];
  for (const C of [A, M, F, S]) for (const f of fresh) { const o = Object.setPrototypeOf(f(), C.prototype), g = Object.setPrototypeOf(fresh[0](), C.prototype); for (let i = 0; i < 300; i++) { len(g); first(g); } out.push(guard(() => len(o)), guard(() => String(first(o)))); }
  say(out.join()); }
// A function gets its properties when they are asked for: before that it has none, and looks like one that lost them.
{ const len = f => f.length, own = f => Object.hasOwn(f, 'length'), bare = () => { const f = (a, b) => 1; delete f.length; delete f.name; return f; }, out = [];
  for (let r = 0; r < 300; r++) { const b = bare(); len(b); own(b); if (r % 60 === 0) { const f = (a, b, c) => 1, g = (a, b) => 1; out.push(len(f), own(g), own(b), len(b), g.name); } } say(out.join()); }
say(total);
