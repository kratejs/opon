// Exceptions that the function throwing them catches itself: a jump in optimized code, with everything as after a real one.
const show = e => e instanceof Error ? e.constructor.name + ':' + e.message : typeof e === 'symbol' ? 'sym' : Object.is(e, -0) ? '-0' : String(e);
function plain(n) { let s = 0; for (let i = 0; i < n; i++) { try { if (i % 3 === 0) throw i; s += 2; } catch (e) { s += e; } } return s; }
function kinds(v) { try { throw v; } catch (e) { return show(e); } }
function nested(n) { let log = 0; for (let i = 0; i < n; i++) { try { try { throw i; } catch (e) { if (e & 1) throw e * 2; log += e; } } catch (f) { log -= f; } } return log; }
function live(n) { let a = 1, b = 'x', c = [n]; for (let i = 0; i < n; i++) { const d = i * 2; try { a += d; if (i % 4 === 1) throw { a, d }; b = 'y' + i; } catch ({ a: x, d: y }) { a = x - y; c.push(y); b += 'z'; } a++; } return [a, b, c.length, c[c.length - 1]].join(); }
function inLoop(n) { let s = ''; outer: for (let i = 0; i < n; i++) { for (let k = 0; k < 5; k++) try { if (k === i % 5) throw k; if (k > 3) break outer; } catch (e) { if (e > 2) continue outer; s += e; } } return s; }
function finals(n) { let s = 0; for (let i = 0; i < n; i++) { try { try { if (i & 1) throw i; s++; } finally { s += 10; } } catch (e) { s += e; } } return s; }
function closes(n) { const fs = []; for (let i = 0; i < n; i++) { try { throw i; } catch (e) { fs.push(() => e++); } } return fs.reduce((s, f) => s + f() + f(), 0); }
function other(n) { const f = x => { if (x % 5 === 2) throw new RangeError('no ' + x); return x; }; let s = 0; for (let i = 0; i < n; i++) try { s += f(i); if (i % 7 === 0) throw 'seven'; } catch (e) { s += e.length ?? e.message.length; } return s; }
function* gen(n) { for (let i = 0; i < n; i++) try { if (i & 1) throw i; yield i; } catch (e) { yield -e; } }
function rethrow(v) { for (let i = 0; ; i++) try { if (i > 3) throw v; } catch (e) { throw e; } }
function noBinding(n) { let s = 0; for (let i = 0; i < n; i++) try { throw null; } catch { s++; } return s; }
function args(a, b) { try { if (a > b) throw arguments.length; return a; } catch (e) { a = e; return a + b + arguments.length; } }
class Thrower { constructor(x) { try { this.x = x; if (x & 1) throw this; this.y = 1; } catch (t) { t.z = t.x; } } }
const inlined = x => { try { if (x > 2) throw x; return 'low'; } catch (e) { return 'high' + e; } };
for (let round = 0; round < 40; round++) {
  const out = [plain(50), nested(30), live(20), inLoop(12), finals(20), closes(9), other(40), [...gen(6)].join(), noBinding(5), args(1, 2), args(3, 2)];
  for (const v of [1, -0, NaN, 'text', null, undefined, true, Symbol('q'), new Error('e'), 1.5]) out.push(kinds(v));
  try { rethrow(new TypeError('again')); } catch (e) { out.push(show(e)); }
  for (let i = 0; i < 6; i++) { const t = new Thrower(i); out.push(t.x, t.y, t.z, inlined(i)); }
  if (round % 13 === 0) print(out.join(' '));
}
let deep = 0; const down = (n, v) => { if (n) return down(n - 1, v) + 1; throw v; }; for (let i = 0; i < 400; i++) try { down(i % 6, i); } catch (e) { deep += e; } print(deep);
