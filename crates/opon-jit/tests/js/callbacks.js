// Array methods with callbacks: loops that move from Rust to bytecode and into the caller must not show.
const out = [];
const show = v => Array.isArray(v) ? '[' + Array.from({ length: Math.min(v.length, 12) }, (_, i) => i in v ? show(v[i]) : '-').join() + '|' + v.length + ']'
  : v === null || typeof v !== 'object' ? (Object.is(v, -0) ? '-0' : String(v)) : v instanceof Error ? v.name + ':' + v.message : Object.keys(v).map(k => k + show(v[k])).join(';');
function run(name, f, rounds = 60) {
  let last, changes = 0;
  for (let i = 0; i < rounds; i++) {
    let r; try { r = show(f(i)); } catch (e) { r = '!' + show(e); }
    if (r !== last) { changes++; if (changes < 12) print(name, i, r); last = r; }
  }
  print(name, 'changes', changes);
}
const ints = [3, 1, 4, 1, 5, 9, 2, 6], doubles = [0.5, 1.5, -0, NaN, 1e300], mixed = [1, 'a', null, undefined, 2.5, { q: 1 }, [7]];
const holes = [1, , 3, , , 6], tail = [1, 2, , ,], none = [];

// Every method over every sort of array, with small callbacks.
const arrays = { ints, doubles, mixed, holes, tail, none };
for (const key in arrays) {
  const a = arrays[key];
  run('forEach ' + key, () => { let s = ''; const r = a.forEach((v, i, all) => { s += typeof v + i + (all === a); }); return s + r; });
  run('map ' + key, () => a.map((v, i) => typeof v === 'number' ? v + i : v));
  run('filter ' + key, () => a.filter((v, i) => i & 1));
  run('some ' + key, () => a.some(v => v === 5) + ',' + a.some(v => v > 1000));
  run('every ' + key, () => a.every(v => v !== 5) + ',' + a.every(v => true));
  run('find ' + key, () => [a.find(v => v > 3), a.find(v => v === undefined), a.findIndex(v => v > 3), a.findIndex(v => v === undefined)]);
  run('reduce ' + key, () => [a.reduce((s, v, i) => s + String(v) + i, ''), a.reduce((s, v) => s + v)]);
  run('last ' + key, () => [a.findLast(v => v), a.findLastIndex(v => v), a.reduceRight((s, v) => s + '' + v, '')]);
}

// `this`, extra and missing arguments, and callbacks of other sorts.
run('this', i => { const r = []; ints.forEach(function (v) { 'use strict'; r.push(this === undefined ? v : this.k); }, i & 1 ? { k: i & 3 } : undefined); return r; });
run('sloppy this', () => { let n = 0; [1, 2].forEach(function () { if (this === globalThis) n++; }); [1].map(function () { n += typeof this === 'object' && this.valueOf(); }, 5); return n; });
run('extra', () => ints.map((v, i, a) => a.length, null, 1, 2));
run('arguments', () => ints.map(function () { return arguments.length + arguments[1]; }));
run('rest', () => ints.map((...all) => all.length));
run('bound', () => ints.map((function (a, b) { return this.x + a + b; }).bind({ x: 1 }, 10)));
run('native', () => ['1', '2', '3'].map(Number).concat(['1', '2', '3'].map(parseInt)));
run('not callable', i => ints.map([undefined, null, 5, {}, 'x'][i % 5]));
run('class', () => ints.map(class A { }));
run('generator', () => ints.map(function* () { yield 1; }).length);
run('async', () => ints.map(async v => v).every(p => p instanceof Promise));
run('none', () => [].reduce((a, b) => a + b));
run('only holes', () => [, , ,].reduce((a, b) => a + b));
run('first hole', () => [, 1, 2].reduce((a, b) => a + b));
run('undefined first', () => ints.reduce((a, b) => a + b, undefined));

// The array changes while it is visited.
run('grow', () => { const a = [1, 2, 3]; let n = 0; a.forEach(v => { a.push(v); n += v; }); return [n, a.length]; });
run('shrink', () => { const a = [1, 2, 3, 4, 5, 6]; let s = ''; a.forEach((v, i) => { s += v; if (i === 2) a.length = 4; }); return s; });
run('shrink map', () => { const a = [1, 2, 3, 4, 5, 6]; return a.map((v, i) => { if (i === 2) a.length = 4; return v * 2; }); });
run('empty find', () => { const a = [1, 2, 3, 4]; let s = ''; a.find((v, i) => { s += v; a.length = 0; }); return s; });
run('delete', () => { const a = [1, 2, 3, 4, 5]; let s = ''; a.forEach((v, i) => { s += v; delete a[i + 1]; }); return s; });
run('delete filter', () => { const a = [1, 2, 3, 4, 5]; return a.filter((v, i) => { delete a[4]; return true; }); });
run('write', () => { const a = [1, 2, 3, 4]; return a.map((v, i) => { a[i + 1] = v * 10; return v; }); });
run('shift', () => { const a = [1, 2, 3, 4]; return a.map(() => a.shift()); });
run('sparse', () => { const a = [1, 2, 3, 4]; return a.map((v, i) => { if (i === 1) a[1e8] = 1; return v; }); });
run('accessor', () => { const a = [1, 2, 3, 4]; let n = 0; return a.map((v, i) => { if (i === 0) Object.defineProperty(a, 2, { get() { return 'got' + ++n; }, configurable: true }); return v; }); });
run('freeze', () => { const a = [1, 2, 3]; return a.map((v, i) => { Object.freeze(a); return v + 1; }).concat(Object.isFrozen(a)); });
run('proxy', () => new Proxy([1, 2, 3], {}).map(v => v + 1));
run('array-like', () => [Array.prototype.map.call({ length: 3, 0: 'a', 2: 'c' }, v => v + v), Array.prototype.filter.call('hello', c => c > 'g')]);
run('typed', () => [...new Int8Array([1, 2, 3]).map(v => v * 100)]);

// Species, subclasses and changed constructors.
class Sub extends Array { twice() { return this.map(v => v * 2); } }
run('subclass', () => { const s = Sub.from([1, 2, 3]), r = s.twice(), f = s.filter(v => v > 1); return [r instanceof Sub, r.length, f instanceof Sub, f.length, s.reduce((a, b) => a + b)]; });
run('constructor', i => { const a = [1, 2, 3]; if (i % 7 === 6) a.constructor = { [Symbol.species]: function (n) { this.n = n; } }; const r = a.map(v => v + 1); return [Array.isArray(r), r[1]]; });
run('species', i => {
  const old = Object.getOwnPropertyDescriptor(Array, Symbol.species);
  if (i % 9 === 8) Object.defineProperty(Array, Symbol.species, { get() { return Sub; }, configurable: true });
  try { return [ints.map(v => v) instanceof Sub, ints.filter(v => v) instanceof Sub]; } finally { Object.defineProperty(Array, Symbol.species, old); }
});

// Exceptions, stacks and who called.
run('throw', i => { let n = 0; try { ints.forEach(v => { n += v; if (v === 5 && i % 3 === 2) throw new RangeError('at ' + n); }); } catch (e) { return [n, e.message]; } return n; });
function where() { return new Error('x').stack.split('\n').slice(0, 5).map(l => l.trim().replace(/\(?\S*[/\\]/, '')).join(' < '); }
run('stack', () => { let s; ints.map(function callback(v) { if (v === 9) s = where(); return v; }); return s; });
function strictly() { 'use strict'; return ints.map(function inner(v) { return v === 4 ? where() : ''; }).join(''); }
run('stack of tail call', () => strictly());
run('stack limit', () => { const old = Error.stackTraceLimit; Error.stackTraceLimit = 2; try { return ints.map(function deep() { return where(); })[3]; } finally { Error.stackTraceLimit = old; } });
run('sites', () => {
  const old = Error.prepareStackTrace; Error.prepareStackTrace = (e, sites) => sites.map(s => s.getFunctionName() + ':' + s.getLineNumber()).slice(0, 3).join();
  try { return ints.map(function named() { return new Error('s').stack; })[2]; } finally { Error.prepareStackTrace = old; }
});
run('below', () => { const o = {}; ints.map(function lower() { Error.captureStackTrace(o, lower); }); return o.stack.split('\n').length; });
run('below native', () => { const o = {}; ints.map(function lower() { Error.captureStackTrace(o, Array.prototype.map); }); return o.stack.split('\n').length; });
function sloppy() { return sloppy.caller; }
run('caller', () => ints.map(function by() { return sloppy() === by; }).concat(ints.map(sloppy)));
run('uncallable inside', () => ints.map(v => v.nothing()));

// Inlined into callers, with captured variables, and many callbacks in one place.
function each(xs, f) { let r = 0; for (let i = 0; i < 3; i++) xs.forEach(f); return r; }
let sum = 0;
const adders = [v => { sum += v; }, v => { sum -= v; }, v => { sum ^= v; }, function (v) { sum += v * 2; }];
run('many', i => { sum = 0; each(ints, adders[i & 3]); return sum; });
function closures(n) { let t = 0; for (let i = 0; i < n; i++) { let k = i; ints.forEach(v => { k += v; }); t += k; } return t; }
run('captured', () => closures(9));
function nested(n) { return [1, 2, 3].map(a => [4, 5].map(b => a * b + n).reduce((x, y) => x + y, 0)); }
run('nested', i => nested(i % 3));
function chain(xs) { return xs.map(v => v + 1).filter(v => v % 2 === 0).reduce((a, b) => a + b, 0); }
run('chain', i => chain(i < 40 ? ints : doubles));
function types(xs) { let s = 0; for (let i = 0; i < 30; i++) s = xs.reduce((a, b) => a + b, s); return s; }
run('types', i => types(i < 20 ? ints : i < 30 ? doubles : i < 40 ? ['a', 'b'] : mixed));
function recursive(n) { return n === 0 ? 1 : [n, n - 1].map(m => m === n ? recursive(n - 1) : 1).reduce((a, b) => a + b); }
run('recursive', () => recursive(9), 8);
function early(xs, w) { for (let i = 0; i < 20; i++) { const f = xs.find(v => v === w); if (f !== undefined) return f + i; } return -1; }
run('early', i => early(ints, i % 10));
run('large', () => { const a = Array.from({ length: 3000 }, (_, i) => i); let s = 0; a.forEach(v => { s += v; }); return [s, a.map(v => v * 2)[2999], a.filter(v => v % 3 === 0).length, a.reduce((x, y) => x + y), a.every(v => v >= 0), a.findIndex(v => v === 2500)]; }, 6);
run('overflow', () => { let a = [1073741824, 1073741824, 5]; return a.reduce((x, y) => x + y) + a.reduce((x, y) => x * y, 3); });

// The prototype has elements: holes are not holes any more.
run('prototype', i => {
  if (i === 30) Array.prototype[1] = 'proto';
  if (i === 45) delete Array.prototype[1];
  return [holes.map(v => v), holes.filter(() => true), holes.reduce((a, b) => a + '' + b, ''), holes.find(v => v === 'proto')];
});
run('names', () => ['map', 'forEach', 'reduce'].map(n => { const f = Array.prototype[n]; return f.name + f.length + f.toString().includes('[native code]') + Object.getOwnPropertyNames(f); }));
