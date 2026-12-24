// `switch` over ints: tables of all sizes, with holes and shared bodies, over values of every sort; and places that see many shapes.
const say = typeof print === 'function' ? print : console.log;
const hash = list => { let h = 0; for (const x of list) { const s = String(x); for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0; } return h; };
// Cases by a rule, so that every table differs: some fall through, some share a body, some are missing.
const make = (n, from, step, last) => new Function('v', `let r = 0; switch (v) { ${Array.from({ length: n }, (_, k) => { const c = `case ${from + k * step}:`; return k % 7 === 3 ? c : k % 5 === 4 ? `${c} r += ${k};` : `${c} r += ${k * 3 + 1}; break;`; }).join(' ')} ${last} } return r;`);
const odd = [undefined, null, true, false, '1', '', NaN, Infinity, -Infinity, 1.5, -0, 2 ** 31, -(2 ** 31), 2 ** 32 + 1, 5n, {}, [3], Symbol.iterator, 3.0000001];
for (const [n, from, step] of [[4, 0, 1], [5, -2, 1], [9, 10, 3], [40, 0, 1], [64, 1, 1], [65, 1, 1], [90, -20, 2], [200, 5, 1], [700, 0, 1]]) for (const last of ['', 'default: r = -1;', 'default: r = -1; break; case 9999: r = 5;']) {
  const f = make(n, from, step, last), all = [];
  for (let r = 0; r < 6; r++) for (let v = from - 3; v < from + n * step + 3; v++) all.push(f(v));
  for (let r = 0; r < 40; r++) all.push(f(from + r % 5));
  const doubles = []; for (let r = 0; r < 60; r++) { const x = new Float64Array([from + r % 9]); doubles.push(f(x[0]), f(x[0] + 0.5)); }
  const rest = []; for (let r = 0; r < 30; r++) for (const v of odd) rest.push(f(v));
  for (let v = from; v < from + n * step; v++) rest.push(f(v));
  say(n, from, step, hash(all), hash(doubles), hash(rest));
}
// In a loop, in one that a case continues or leaves, and in a function that is built in place.
const kind = k => { switch (k) { case 80: case 81: case 82: case 83: return 'a'; case 90: return 'b'; case 95: case 96: return 'c'; case 100: throw k; case 101: case 102: return 'd'; default: return 'e'; } };
