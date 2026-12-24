// Built-in iterators in loops: maps, sets, arrays, strings and entries, by the quick way and when it does not apply.
const show = v => Array.isArray(v) ? '[' + v.map(show).join() + ']' : typeof v === 'string' ? JSON.stringify(v) : v instanceof Error ? v.name + ':' + v.message : Object.is(v, -0) ? '-0' : String(v);
function run(name, f, rounds = 40) {
  let last, changes = 0;
  for (let i = 0; i < rounds; i++) {
    let r; try { r = show(f(i)); } catch (e) { r = '!' + show(e); }
    if (r !== last) { changes++; if (changes < 10) print(name, i, r); last = r; }
  }
  print(name, 'changes', changes);
}
const map = new Map([[1, 'one'], ['two', 2], [3.5, null], [NaN, undefined], [-0, 'zero']]), set = new Set([1, 'x', 2.5, undefined, NaN]);
const numbers = new Map(Array.from({ length: 50 }, (_, i) => [i, i * 2])), str = 'aé𝒳\ud800b', arr = [1, , 3.5, 'x'];
run('map pairs', () => { let s = ''; for (const [k, v] of map) s += show(k) + '=' + show(v) + ';'; return s; });
run('map entry', () => { const all = []; for (const e of map) all.push(e); all[0][0] = 'mine'; return [all, all[0] === all[1], map.get(1)]; });
run('map keys', () => { let s = ''; for (const k of map.keys()) s += show(k); for (const v of map.values()) s += show(v); return s; });
run('sum', () => { let s = 0; for (const [k, v] of numbers) s += k * v; for (const k of numbers.keys()) s -= k; for (const v of numbers.values()) s += v; return s; });
run('set', () => { let s = ''; for (const v of set) s += show(v); for (const [a, b] of set.entries()) s += show(a) + show(b); return s; });
run('entries', () => { let s = ''; for (const [i, v] of arr.entries()) s += i + show(v); for (const i of arr.keys()) s += i; for (const v of arr.values()) s += show(v); return s; });
run('typed entries', () => { let s = 0; for (const [i, v] of new Float64Array([1, 2.5, 3]).entries()) s += i * v; for (const v of new Uint8Array([5, 6]).values()) s += v; return s; });
run('string', () => { let s = [], n = 0; for (const c of str) { s.push(c); n += c.length; } return [s, n]; });
run('three', () => { let s = ''; for (const [a, b, c = 'none', ...rest] of map) s += show(a) + c + rest.length; return s; });
run('swap', () => { let a = 1, b = 2; for (let i = 0; i < 9; i++) [a, b] = [b, a + b]; return [a, b]; });

// Several sorts of iterator in one loop.
function total(it) { let n = 0; for (const x of it) n += Array.isArray(x) ? x.length : 1; return n; }
const things = [() => map, () => set, () => str, () => arr, () => map.keys(), () => arr.entries(), () => set.entries(), function* () { yield 1; yield [2, 3]; }];
run('one kind first', i => total(i < 20 ? map : things[i % 8]()));
run('all kinds', i => total(things[i % 8]()));
run('keys first', i => { let s = ''; for (const x of i < 20 ? map.keys() : i < 30 ? map.entries() : map.values()) s += show(x); return s; });

// Changed while they are visited.
run('grow', () => { const m = new Map([[1, 1]]); let n = 0; for (const [k, v] of m) { n += v; if (k < 20) m.set(k + 1, k); } return n; });
run('shrink', () => { const m = new Map([[1, 1], [2, 2], [3, 3], [4, 4]]); let s = ''; for (const [k] of m) { s += k; m.delete(k + 1); } return s; });
run('clear', () => { const s = new Set([1, 2, 3, 4]); let n = 0; for (const v of s) { n += v; if (v === 2) { s.clear(); s.add(9); } } return n; });
run('array grows', () => { const a = [1, 2]; let n = 0; for (const [i, v] of a.entries()) { n += v; if (i < 9) a.push(i); } return n; });
run('array gets sparse', () => { const a = [1, 2, 3]; let n = ''; for (const [i, v] of a.entries()) { n += i + ':' + v + ' '; if (i === 1) { a[2] = 7; a.length = 5; a[4e6] = 1; a.length = 6; } } return n; });
run('array gets getter', () => { const a = [1, 2, 3]; let n = ''; for (const v of a.values()) { n += v; if (v === 1) Object.defineProperty(a, 2, { get: () => 'got' }); } return n; });

// Left early, and iterators used further.
run('break', () => { const it = map.entries(); let s = ''; for (const [k] of it) { s += show(k); if (k === 'two') break; } for (const [k] of it) s += '|' + show(k); for (const x of it) s += 'more'; return s + it.next().done; });
run('throw', () => { const it = set.values(); try { for (const v of it) if (v === 'x') throw new Error('out ' + v); } catch (e) { return [e.message, it.next().value]; } });
run('label', () => { let n = 0; outer: for (const [a] of numbers) { for (const [b] of numbers) { if (b > a) continue outer; if (a > 9) break outer; n += b; } } return n; });
run('return', () => { let closed = 0; map.keys().__proto__.return = function () { closed++; return {}; }; try { for (const k of map) break; for (const k of map.keys()) if (k === 'two') break; for (const k of map) { } return closed; } finally { delete map.keys().__proto__.return; } });

// Patched protocols.
const MapIterator = Object.getPrototypeOf(map.entries()), next = MapIterator.next;
run('patched next', i => {
  if (i === 30) MapIterator.next = function () { const r = next.call(this); if (!r.done) r.value = ['patched', r.value]; return r; };
  if (i === 35) MapIterator.next = next;
  let s = ''; for (const [k] of map) s += show(k); return s;
});
run('own next', i => { const it = map.entries(); if (i > 30) it.next = () => ({ done: i % 2 === 0, value: [it.next = null, 1] }); let n = 0; for (const [k] of it) if (++n > 4) break; return n; });
run('patched iterator', i => { const m = new Map([[1, 2]]); if (i > 25) m[Symbol.iterator] = function* () { yield ['mine', 1]; }; let s = ''; for (const [k] of m) s += k; return s; });
const ArrayIterator = Object.getPrototypeOf([][Symbol.iterator]()), arrayNext = ArrayIterator.next;
run('patched destructuring', i => {
  if (i === 30) ArrayIterator.next = function () { const r = arrayNext.call(this); if (!r.done) r.value = 'p' + show(r.value); return r; };
  try { let s = ''; for (const [k, v] of map) { s += show(k) + show(v); if (s.length > 40) break; } return s; } finally { ArrayIterator.next = arrayNext; }
});

// Templates and joining.
run('template', i => { const n = i % 4 === 3 ? -i : i & 1; return [`${n}`, `a${n}b`, `${n}${n}`, `é${n}`, `𝒳${n}${'x'.repeat(70)}`.length, `${-0}${1.5}${null}${undefined}${true}`, `${''}${''}`, `${[1, 2]}`, `${{ toString() { return 'obj'; } }}!`]; });
run('template order', () => { let log = ''; const o = k => ({ toString() { log += k; return k; } }); return `${o('a')}${1}${o('b')}` + log; });
run('template symbol', () => `x${Symbol('s')}`);
run('string and int', i => { let s = ''; for (let k = -3; k < 9; k++) s += k; return [s, 5 + s, s + 2147483647, '' + -2147483648, 1 + '', (i & 1) + 'é']; });
const fns = [x => x + 1, function (x, y) { return x + String(y); }, (x, ...r) => x + r.length, x => [x].length, class { }, Math.abs, async x => x, function* () { }, (x => x * 2).bind(null, 4), 5];
run('many callees', i => { let r = []; for (let k = 0; k < 20; k++) { try { const v = fns[(i < 20 ? k % 4 : k % 10)](k); r.push(typeof v === 'object' ? 'o' : v); } catch (e) { r.push(e.message); } } return r; });
function parts(a, b, c, d, e) { return [`${a}${b}${c}${d}${e}`, `<${a}|${b}>`, a + `${b}`, `${a}` + b + c].join(); }
const pieces = [1, 'x', -5, 2.5, 'é', null, true, undefined, 2147483647, '𝒳', 'long '.repeat(20), 10n, [3], { toString: () => 'T' }];
run('parts', i => { let s = ''; for (let k = 0; k < 8; k++) { const p = j => pieces[i < 15 ? (k + j) % 3 : i < 25 ? (k + j * 3) % 11 : (k * 5 + j) % 14]; s += parts(p(0), p(1), p(2), p(3), p(4)); } return s.length > 300 ? s.length + s.slice(-200) : s; });
run('sum of string', i => { let s = i > 30 ? 0 : ''; for (let k = 0; k < 12; k++) s += i > 25 && k === 9 ? 0.5 : k; for (let k = 0; k < 5; k++) s = k + s; return s; });

// Methods of maps and sets, on them and on what is none.
function use(m, s, k, v) { const a = m.has(k), b = m.get(k), c = m.set(k, v) === m, d = m.get(k), e = s.has(k), f = s.add(k) === s, g = s.has(k); return [a, b, c, d, e, f, g, m.size, s.size]; }
const keys = [0, -0, NaN, 1.5, 1, 1.0, 'a', 'a' + '', undefined, null, true, 10n, map, str, 2 ** 31, 'long '.repeat(9)];
run('methods', () => { const m = new Map(), s = new Set(); let all = []; for (let i = 0; i < 40; i++) all.push(use(m, s, keys[i * 7 % keys.length], i).join(':')); return all.join('|').length + all[39] + [...m.keys()].map(k => typeof k).join(); });
run('no map', i => { const m = i % 9 === 8 ? [new Set(), {}, 5, null, new WeakMap()][i % 5] : new Map([[1, i & 3]]); return use(m, new Set(), 1, 2); });
class Count extends Map { get(k) { return (super.get(k) ?? 0) + 1; } }
run('subclass', i => { const c = i & 1 ? new Count() : new Map(); for (const w of ['a', 'b', 'a']) c.set(w, c.get(w) || 1); return [...c].map(e => e.join('=')); });
run('lengths', i => { let s = 0; for (const [a, b = 9, c = 8] of [[1], [1, 2], [1, 2, 3], [, 5], []].slice(i % 3)) s += (a ?? 7) * 100 + b * 10 + c; return s; });
run('literals', i => { let s = 0; for (let k = 0; k < 5; k++) { const [a, b, c = k] = [k, i & 1 ? undefined : 2]; for (const x of [a, k * 2]) s += x; s += c + (b === undefined); } return s; });
