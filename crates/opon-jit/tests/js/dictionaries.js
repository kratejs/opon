// Questions about objects with so many properties that their shape is theirs alone and changes with them; and push and stores on sparse arrays.
const o = {}; for (let i = 0; i < 3000; i++) o['p' + i] = i; for (let i = 0; i < 2000; i++) delete o['p' + i];
class K {} class L {}
const has = (o) => 'late' in o, own = o => Object.hasOwn(o, 'late'), own2 = o => o.hasOwnProperty('late'), inst = o => o instanceof K;
let r = ''; const all = () => { let s = ''; for (let i = 0; i < 3000; i++) s = [has(o), own(o), own2(o), inst(o)].map(Number).join(''); return s + ' '; };
r += all(); o.late = 1; r += all(); delete o.late; r += all(); Object.setPrototypeOf(o, K.prototype); r += all(); K.prototype.late = 2; r += all(); delete K.prototype.late; r += all(); Object.setPrototypeOf(o, L.prototype); r += all();
const p = {}; for (let i = 0; i < 3000; i++) p['q' + i] = i; const q = Object.create(p); const hq = o => 'late' in o; const f = () => { let n = 0; for (let i = 0; i < 3000; i++) n += hq(q); return n + ' '; }; r += f(); p.late = 1; r += f(); delete p.late; r += f();
const a = []; a[1e6] = 1; const push = (a, v) => a.push(v), put = (a, i, v) => { a[i] = v; }; for (let k = 0; k < 2000; k++) { const s = []; s[1e6] = 1; s.length = k & 1; push(s, k); put(s, s.length, k); if (s.length !== (k & 1) + 2) r += 'len' + s.length; r += k > 1997 ? JSON.stringify(s) : ''; }
(typeof print === 'function' ? print : console.log)(r);
(typeof print === 'function' ? print : console.log)('done');
