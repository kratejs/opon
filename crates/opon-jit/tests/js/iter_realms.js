// Iterators and generators of other realms, which only the runner can make (`newRealm`), in loops that step them on frames of their own or in place.
const expect = (name, got, right) => { print(name, got); if (String(got) !== String(right)) throw new Error(`${name}: ${right} is right`); };
var who = 'A'; const B = newRealm(), C = newRealm(), plain = Array.prototype;
for (const [name, realm] of [['B', B], ['C', C]]) realm.eval(`var who = '${name}';
  var count = function* (n) { for (let i = 0; i < n; i++) yield i + (who === '${name}' && Object.getPrototypeOf([]) === Array.prototype ? 0 : NaN); };
  var steps = n => ({ i: 0, [Symbol.iterator]() { return this; }, next() { 'use strict'; return result(this, n); } });
  var result = function (o, n) { return { value: o.i + (who === '${name}' ? 0 : NaN), done: o.i++ >= n }; };
  var fails = function* (n) { yield* [1, 2]; null.x; };
  var outer = function* (it) { for (const x of it) yield x + (who === '${name}' ? 0 : NaN); };`);
const steps = n => ({ i: 0, [Symbol.iterator]() { return this; }, next() { 'use strict'; return B.result(this, n); } });
function* count(n) { for (let i = 0; i < n; i++) yield i + (who === 'A' ? 0 : NaN); }
const text = `(function (make, plain) { let s = 0; for (const x of make()) { const made = [x]; if (who !== 'A' || Object.getPrototypeOf(made) !== plain) return 'wrong realm'; s += made[0]; }
  if (who !== 'A' || Object.getPrototypeOf([]) !== plain) return 'wrong after it'; return s; })`;
const direct = `(function (make, plain) { let s = 0, r; const g = make(); while (!(r = g.next()).done) { if (who !== 'A' || Object.getPrototypeOf([]) !== plain) return 'wrong realm'; s += r.value; } return who === 'A' ? s : 'wrong after it'; })`;
const makes = { generator: () => B.count(9), 'two in turn': () => (turn++ & 1 ? B : C).count(9), 'own and others': () => (turn++ % 3 ? count : C.count)(9), next: () => B.steps(9), 'tail call into another': () => steps(9), 'around our own': () => B.outer(count(9)), 'around theirs': () => C.outer(B.outer(C.steps(9))) };
let turn = 0;
for (const name in makes) for (const [how, source] of [['loop', text], ['call', direct]]) { const f = (0, eval)(source); let wrong = 0; for (let i = 0; i < 260; i++) if (f(makes[name], plain) !== 36) wrong++; expect(name + ', ' + how, wrong, 0); }
{ const f = (0, eval)(`(function (it) { let s = 0; try { for (const x of it) s += x; } catch (e) { return s + who + (e instanceof other.TypeError); } return 'none'; })`); globalThis.other = B; let wrong = 0; for (let i = 0; i < 260; i++) if (f(B.fails()) !== '3Atrue') wrong++; expect('throws', wrong, 0); }
{ const f = (0, eval)(`(function (it) { const r = it.next(); return Object.getPrototypeOf(r); })`); let own = 0, theirs = 0; for (let i = 0; i < 260; i++) { const p = f(B.count(2)); if (p === Object.prototype) own++; if (p === B.Object.prototype) theirs++; } expect('results', own + ',' + theirs, '0,260'); }
