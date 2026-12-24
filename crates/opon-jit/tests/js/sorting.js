// Sorting with a comparison function: the same calls in the same order, whatever runs the loop.
let seed = 12345;
const random = n => { seed = Math.imul(seed, 1103515245) + 12345 & 0x7fffffff; return (seed >> 8) % n; };
function hash(text) { let h = 0; for (let i = 0; i < text.length; i++) h = Math.imul(h, 31) + text.charCodeAt(i) | 0; return h; }
const shapes = {
  random: n => Array.from({ length: n }, () => random(n * 2)),
  few: n => Array.from({ length: n }, () => random(4)),
  rising: n => Array.from({ length: n }, (_, i) => i),
  falling: n => Array.from({ length: n }, (_, i) => n - i),
  saw: n => Array.from({ length: n }, (_, i) => i % 40),
  halves: n => Array.from({ length: n }, (_, i) => i < n / 2 ? i * 2 : (n - i) * 2 + 1),
  organ: n => Array.from({ length: n }, (_, i) => Math.min(i, n - i)),
  nearly: n => Array.from({ length: n }, (_, i) => random(20) ? i : random(n)),
};
const sizes = [0, 1, 2, 3, 5, 31, 32, 33, 64, 65, 100, 199, 200, 201, 333, 700];
for (const name in shapes) {
  for (const n of sizes) {
    const items = shapes[name](n).map((key, at) => ({ key, at }));
    let log = '', calls = 0;
    const sorted = items.slice().sort((a, b) => { calls++; if (calls < 3000) log += a.at + ',' + b.at + ';'; return a.key - b.key; });
    let ordered = sorted.length === n;
    for (let i = 1; i < n; i++) if (sorted[i - 1].key > sorted[i].key || sorted[i - 1].key === sorted[i].key && sorted[i - 1].at > sorted[i].at) ordered = false;
    print(name, n, calls, hash(log), ordered);
  }
}

// Comparison functions of all sorts, some of them nonsense.
const compare = {
  boolean: (a, b) => a > b, minus: (a, b) => (a > b) - (a < b), nothing: () => undefined, always: () => -1, never: () => 1, nan: () => NaN,
  string: (a, b) => a < b ? '-1' : '1', object: (a, b) => ({ valueOf() { return a - b; } }), half: (a, b) => (a - b) / 2, wild: (a, b) => (a * 7 + b * 13) % 5 - 2,
  bigint: (a, b) => BigInt(a - b), symbol: () => Symbol('x'), reverse: (a, b) => b - a, sum: function (a, b) { return arguments.length - 2 + a - b; },
};
for (const name in compare) {
  for (const n of [3, 50, 300]) {
    for (let round = 0; round < 3; round++) {
      const a = shapes.random(n), b = a.slice();
      let r; try { r = hash(a.sort(compare[name]).join()) + ',' + hash(b.toSorted(compare[name]).join()) + ',' + (b.join() === a.join()); } catch (e) { r = e.name + ':' + e.message + (a.join() === b.join()); }
      print(name, n, r);
    }
  }
}

// What is not compared, and what changes on the way.
const cmp = (a, b) => a.v - b.v;
for (let i = 0; i < 20; i++) {
  const a = Array.from({ length: 250 }, (_, k) => k % 10 === 3 ? undefined : { v: random(100) });
  delete a[17]; delete a[200];
  a.sort(cmp);
  if (i % 5 === 0) print(a.length, a.indexOf(undefined), 249 in a, 247 in a, a.filter(x => x).every((x, k, all) => k === 0 || all[k - 1].v <= x.v));
}
for (let i = 0; i < 6; i++) {
  const a = shapes.random(230); let n = 0;
  try { a.sort((x, y) => { if (++n === 500) { if (i & 1) throw new Error('stop ' + n); a.length = 10; a[3] = 'mine'; } return x - y; }); } catch (e) { print(e.message, a.length); }
  print(a.length, hash(a.join()));
}
function where() { return new Error('x').stack.split('\n').slice(0, 4).map(l => l.trim().replace(/\(?\S*[/\\]/, '')).join(' < '); }
for (let i = 0; i < 3; i++) { let s; shapes.random(300).sort(function order(a, b) { s ??= where(); return a - b; }); print(s); }
Array.prototype[0] = 'proto';
print(hash(shapes.random(260).sort((a, b) => b - a || 0).join()));
delete Array.prototype[0];
