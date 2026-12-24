// Short strings are written eight bytes at a time into cells of 32 or 48 bytes: nothing of that may get into the next cell. For this to show, the
// next cell has to be alive: so the heap is filled with small things, every second one is dropped, and the joined strings go into the gaps.
const say = typeof print === 'function' ? print : console.log;
const A = 'abcdefghijklmnopqrstuvwxyz', texts = Array.from({ length: 25 }, (_, n) => A.slice(0, n)), ints = [0, 7, 42, 123, 4567, 89012, 345678, 9012345, 67890123, 100000000, -5, -1234567];
// Each with constants of its own around the parts, so that the places are known when they are compiled.
const shapes = [s => `${s}:`, s => `a${s}:`, s => `ab${s}:`, s => `case ${s}:`, s => `case ${s}; `, s => `1234567${s}.`, s => `12345678${s}.`, s => `123456789${s}..`, s => `12345678901${s}!`, s => `${s}1234567`, s => `x${s}123456`, s => `xyz${s}12345678`, s => `${s}`, s => `-${s}`, s => `abcdefgh${s}`,
  s => `${s}:${s}`, s => `${s}:${s};`, s => `(${s},${s})`, s => `<${s}><${s}>.`, s => s + ':' + s + '!', s => 'k' + s + '=', s => '' + s + s, s => `ab${s}cd${s}ef`];
let wrong = 0, count = 0;
const check = (kept, what) => { for (let i = 0; i < kept.length; i++) { const k = kept[i]; if (k !== null && (k.s !== 'keep' + i % 1000 || k.a.length !== 2 || k.a[0] !== i || k.o.v !== i || k.t !== 'the longer one ' + i % 1000)) { wrong++; if (wrong < 5) say('OVERWRITTEN', what, i); return; } } };
const garbage = n => { let g = null; for (let i = 0; i < n; i++) { g = { g, i, s: 'g' + i, l: 'garbage of the larger sort ' + i }; if (i % 50 === 0) g = null; } return g; };
function round(f, list, r) {
  const kept = [], got = [];
  for (let i = 0; i < 600; i++) kept.push({ s: 'keep' + i % 1000, t: 'the longer one ' + i % 1000, a: [i, i], o: { v: i } });
  for (let i = r & 1; i < kept.length; i += 2) kept[i] = null;
  garbage(1500);
  for (let i = 0; i < 400; i++) got.push(f(list[i % list.length]));
  check(kept, 'before'); garbage(500); check(kept, String(f));
  for (let i = 0; i < got.length; i++) { const s = list[i % list.length], w = got[i]; count++; if (w.length !== f(s).length || w !== f(s)) wrong++; }
  return got[got.length - 1];
}
let last = '';
for (const f of shapes) for (let r = 0; r < 4; r++) { last = round(f, r < 2 ? texts : ints, r) + round(f, r < 2 ? texts.slice(3, 14) : ints.slice(2, 7), r); }
say('joined', count, 'wrong', wrong, last);
// The same for what is made of ints and of parts alone.
for (const f of [n => String(n), n => (n | 0).toString(), n => A.slice(0, n & 15), n => A.substring(n & 7, 20), n => A.slice(n & 15, 24) + n]) for (let r = 0; r < 4; r++) last = round(f, ints, r); say('others', count, 'wrong', wrong, last);
