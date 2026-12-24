// Generators whose bodies are built into the loop that steps them.
const out = [], show = (...a) => out.push(a.join(' ')); const N = 40, rare = k => k % 20 === 19;
const run = (name, f) => { for (let k = 0; k < N; k++) { const r = f(k); if (rare(k)) show(name, k, r); } };
const mix = it => { let s = 7; for (const x of it) s = s * 5 + x | 0; return s; };
function* range(a, b) { for (let i = a; i < b; i++) yield i; }
function* three(x) { yield x; yield x + 1; yield x * 2.5; }
function* none() { }
function* waits(n) { let got = 0; while (n-- > 0) { got = yield n; if (got !== undefined) throw new Error('got ' + got); } return 'end'; }
run('range', k => mix(range(0, 30 + k))); run('three', k => mix(three(k))); run('none', k => mix(none())); run('waits', k => mix(waits(9)));
// Values of every sort that live over a yield, changed on some ways only.
function* kinds(n) { let i = 1, d = 0.5, b = false, s = '', o = { n: 0 }, u, big = 2147483000, same = 'same'; for (let k = 0; k < n; k++) { yield k & 1 ? d : i; if (k % 3 === 0) { d *= 1.25; b = !b; } if (k % 5 === 0) { s += k; o = { n: o.n + 1, s }; } if (k === 7) u = [i, d]; big += 100; i += b ? 2 : 1; } yield [i, d, b, s, o.n, o.s, u, big, same].join(); }
run('kinds', () => { let s = ''; for (const x of kinds(17)) s += x + ';'; return s; });
// Generators in generators, delegation, loops in the body, recursion.
function* odd(it) { for (const x of it) if (x % 2) yield x; }
function* twice(it) { for (const x of it) { yield x; yield -x; } }
function* pairs(n) { for (let i = 0; i < n; i++) for (let j = i; j < n; j++) yield i * 10 + j; }
function* sums(n) { let s = 0; for (let i = 0; i < n; i++) { for (let j = 0; j < i; j++) s = s * 3 + j | 0; yield s; } }
function* all(n) { yield* range(0, n); yield* [1, 2]; return 5; }
function* tree(n) { if (n > 0) { yield* tree(n - 1); yield n; yield* tree(n - 1); } }
function* walk(n) { if (n > 0) { for (const x of walk(n - 1)) yield x; yield n; for (const x of walk(n - 1)) yield x; } }
run('odd', k => mix(odd(range(k, 40)))); run('twice', () => mix(twice(odd(range(0, 20))))); run('pairs', () => mix(pairs(7))); run('sums', () => mix(sums(12))); run('all', () => mix(all(9))); run('tree', () => mix(tree(4))); run('walk', () => mix(walk(4)));
// Leaving in the middle, with `finally` in the generator, and going on afterwards.
let log = 0; function* careful(n) { try { for (let i = 0; i < n; i++) yield i; } finally { log += 1000; } }
run('break', k => { log = 0; let s = 0; for (const x of careful(20)) { if (x === k) break; s += x; } return s + ':' + log; });
run('again', k => { const g = range(0, 20); let s = 0; for (const x of { [Symbol.iterator]: () => ({ next: () => g.next() }) }) { s += x; if (x > 5) break; } for (const x of g) s = s * 2 + x | 0; for (const x of g) s = 'never'; return s; });
run('done', k => { const g = three(1); g.next(); let s = mix(g); return s + ':' + mix(g) + JSON.stringify(g.next()); });
run('return', k => { const g = range(0, 20); let s = 0; for (const x of g) { s += x; if (x === 6) g.return(3); } return s; });
run('throw', k => { const g = careful(30); let s = 0; log = 0; try { for (const x of g) { s += x; if (x === 9) g.throw(new Error('in')); } } catch (e) { s += e.message; } return s + ':' + log + JSON.stringify(g.next()); });
run('mixed', k => { const g = range(0, 60); let s = 0; for (const x of g) { s = s * 3 + x | 0; if (x % 7 === 0) s += g.next().value; if (x % 11 === 0) { const [a, b] = [g.next().value, g.next('text').value]; s += a - b; } } return s; });
// Exceptions out of the body, and caught in it.
function* bad(n) { let i = 0; for (; ;) { if (i === n) null.x; yield i++; } }
function* holds(n) { let c = 0; for (let i = 0; i < n; i++) { try { if (i % 4 === 3) throw i; yield i; } catch (e) { c += e; yield -e; } } yield c; }
run('bad', k => { let s = 0, e; try { for (const x of bad(5 + k % 9)) s += x; } catch (x) { e = x.constructor.name; } return s + e; }); run('holds', () => mix(holds(19)));
// A generator that steps itself is running; so is one whose body calls out.
let me; function* self() { for (let i = 0; i < 9; i++) { let e = 'fine'; if (i === 5) try { me.next(); } catch (x) { e = x.constructor.name; } yield e; } }
run('self', () => { me = self(); let s = ''; for (const x of me) s += x[0]; return s; });
const calls = f => f(); function* outward(o) { for (let i = 0; i < 12; i++) { o.sum += calls(() => i * 2); if (i % 5 === 4) o.list.push([i]); yield o.sum; } }
run('outward', () => { const o = { sum: 0, list: [] }; return mix(outward(o)) + ':' + o.list; });
class Tree { #kids; constructor(v, ...kids) { this.v = v; this.#kids = kids; } *[Symbol.iterator]() { yield this.v; for (const k of this.#kids) yield* k; } *own() { yield this.v; for (const k of this.#kids) for (const x of k.own()) yield x; } }
const t = new Tree(1, new Tree(2, new Tree(3)), new Tree(4), new Tree(5, new Tree(6), new Tree(7))); run('class', () => mix(t) + ':' + mix(t.own()));
// The sort of generator changes, `next` is replaced, and arguments of every sort.
const makes = [() => range(0, 9), () => three(4), () => odd([1, 2, 3]), () => [4, 5], () => new Set([1])]; { let s = 0; for (let k = 0; k < 200; k++) s = s * 3 + mix(makes[k < 80 ? 0 : k % 5]()) | 0; show('sorts', s); }
function* rest(a, b = 5, ...c) { yield a; yield b; yield c.length; yield arguments.length; } run('rest', () => mix(rest(1)) + ':' + mix(rest(1, 2, 3, 4)));
{ const proto = Object.getPrototypeOf(range.prototype), next = proto.next; let n = 0, s = 0; for (let k = 0; k < N; k++) { if (k === 30) proto.next = function (v) { n++; return next.call(this, v); }; s = s * 3 + mix(range(0, 9)) | 0; } proto.next = next; show('patched', s, n); }
run('pattern', k => { const [a, b, ...c] = range(k, k + 5), [d, e, f, g] = three(2), [h, i] = none(); return [a, b, c, d, e, f, g, h, i].join(); });
run('nested loops', () => { let s = 0; for (const x of range(0, 6)) for (const y of range(x, 6)) for (const z of three(y)) s = s * 3 + x + y + z | 0; return s; });
// With `eval` every register counts as needed, all the time.
run('with eval', k => { var s = '', list = [[1, 2], [3, 4], [5, k]]; function* gen(l) { for (var t of l) yield t; } for (var [a, b] of gen(list)) { s += a + ',' + b + ';'; } const it = gen(list); eval('for (var [a, b] of it) s += b;'); for (const x of gen(list)) { s += x.length; eval(''); } for (let r, g = gen(list); !(r = g.next()).done;) s += r.value[1]; return s; });
{ let s = 0, n = 0; for (const x of (function* () { for (; ;) yield n++; })()) { s = s + x | 0; if (n > 20000) break; } show('long', s, n); }
run('garbage', () => { let s = 0; for (const o of (function* () { for (let i = 0; i < 40; i++) yield { i, text: 'n' + i, list: [i, [i]] }; })()) s += o.i + o.text.length + o.list[1][0]; return s; });
(typeof print === 'function' ? print : console.log)(out.join('\n'));
