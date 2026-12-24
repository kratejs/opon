// `next` of generators called directly, with their bodies built in place and mostly no result object.
const out = [], show = (...a) => out.push(a.join(' ')); const N = 40;
const run = (name, f) => { for (let k = 0; k < N; k++) { const r = f(k); if (k % 20 === 19) show(name, k, r); } };
function* range(a, b) { for (let i = a; i < b; i++) yield i; return 'end' + b; }
function* echo(n) { let s = 0, got; for (let i = 0; i < n; i++) { got = yield s; s = s * 3 + (got === undefined ? 1 : got) | 0; } return got; }
function* careful(n) { let c = 0; try { for (let i = 0; i < n; i++) { try { c += yield i; } catch (e) { c += 1000 + e; } } } finally { c += 7; yield 'left' + c; } return c; }
run('while', k => { const g = range(0, 30 + k); let s = 0, r; while (!(r = g.next()).done) s = s * 3 + r.value | 0; return s + r.value; });
run('value', k => { const g = range(k, 90); let s = 0; for (let i = 0; i < 30; i++) s += g.next().value; return s; });
run('parts', k => { const g = range(k, k + 9); let s = ''; for (; ;) { const { value, done } = g.next(); s += value + (done ? '!' : ','); if (done) return s; } });
run('sent', k => { const g = echo(25); let r = g.next('lost'); for (let i = 0; i < 26; i++) r = i % 5 ? g.next(i) : g.next(); return JSON.stringify(r) + JSON.stringify(g.next(1)); });
run('sent any', k => { const g = echo(9), a = [1, 2.5, null, '7', true, undefined, { valueOf: () => 4 }, [3]]; let s = ''; g.next(); for (const v of a) s += g.next(v, 'extra').value + ';'; return s; });
run('kept', k => { const g = range(0, 25), all = []; for (let i = 0; i < 28; i++) { const r = g.next(); r.i = i; if (i % 6 === 0 || r.done) all.push(r); } all[0].value = 'mine'; return JSON.stringify(all) + Object.keys(all[1]); });
run('after the end', k => { const g = range(0, 3); let s = ''; for (let i = 0; i < 7; i++) { const r = g.next(); s += r.value + ':' + r.done + ' '; } return s; });
run('modes', k => { const g = careful(40); let s = 0, r; for (let i = 0; i < 30; i++) { r = i % 9 === 8 ? g.throw(i) : g.next(i); s = s * 3 + r.value | 0; } const a = g.return('early'), b = g.next(5), c = g.next(); return [s, a.value, a.done, b.value, b.done, c.value, c.done]; });
const thrower = function* (n) { let i = 0; for (; ;) { if (i === n) throw new RangeError('at ' + i); yield i++; } };
run('throws', k => { const g = thrower(6 + k % 5); let s = 0, e; try { for (; ;) s += g.next().value; } catch (x) { e = x.name + x.message; } return s + e + JSON.stringify(g.next()); });
let me; const inner = function* () { for (let i = 0; i < 8; i++) { let t = 'ok'; if (i === 5) try { me.next(); } catch (e) { t = e.constructor.name; } yield t; } };
run('running', () => { me = inner(); let s = '', r; while (!(r = me.next()).done) s += r.value; return s; });
// Two at once, one in another, handed around, and `next` taken off its object.
run('zip', k => { const a = range(0, 20), b = range(5, 60); let s = 0; for (; ;) { const x = a.next(), y = b.next(); if (x.done || y.done) return s + '/' + x.done + y.done; s = s * 3 + x.value * y.value | 0; } });
function* taken(g, n) { let r; while (n-- > 0 && !(r = g.next()).done) yield r.value * 2; } run('take', k => { let s = 0; for (const x of taken(range(3, 50), 11)) s = s * 3 + x | 0; const g = taken(range(3, 9), 11); let r; while (!(r = g.next()).done) s += r.value; return s; });
const { next } = range.prototype.__proto__; run('call', k => { const g = range(0, 12); let s = 0, r; while (!(r = next.call(g)).done) s += r.value; return s; });
run('not one', k => { let s = ''; for (const o of [range(0, 2), {}, null, [][Symbol.iterator](), 5, range(4, 6)]) { try { s += JSON.stringify(next.call(o)); } catch (e) { s += e.constructor.name; } try { const p = { next, o }; s += p.next().value; } catch (e) { s += e.constructor.name[0]; } } return s; });
(function () { 'use strict'; const step = g => g.next(); run('tail', k => { const g = range(0, 15); let s = 0, r; while (!(r = step(g)).done) s = s * 3 + r.value | 0; return s + r.value; }); })();
run('mixed', k => { const gs = [range(0, 9), echo(9), careful(9), range(1, 4)]; let s = 0; for (let i = 0; i < 24; i++) { const r = gs[k < 25 ? 0 : i & 3].next(i); s = s * 3 + (r.done ? 1 : r.value | 0) | 0; } return s; });
run('alloc', k => { const g = (function* () { for (let i = 0; i < 40; i++) yield { i, a: [i, 't' + i] }; })(); let s = 0, r; const keep = []; while (!(r = g.next()).done) { s += r.value.a[1].length + r.value.i; if (r.value.i % 9 === 0) keep.push(r); } return s + keep.map(x => x.value.a).join(); });
{ let n = 0, s = 0; const g = (function* () { for (; ;) yield n++; })(); while (n < 20000) s = s + g.next().value | 0; show('long', s, n); }
(typeof print === 'function' ? print : console.log)(out.join('\n'));
