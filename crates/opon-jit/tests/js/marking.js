// What long lists, tables and texts keep alive, and what `fill` and `repeat` make with room to spare.
const churn = n => { let s = 0; for (let i = 0; i < n; i++) s += [i, { i }].length; return s; };
// Objects between numbers, at every place of the parts that a list is marked in.
for (const size of [127, 128, 129, 256, 300, 1000]) {
  const list = Array.from({ length: size }, (_, i) => i);
  for (const at of [0, 1, 126, 127, 128, 129, 255, 256, 299, 999]) if (at < size) list[at] = { at, text: 'at ' + at };
  churn(3000);
  let found = 0, sum = 0;
  list.forEach((v, i) => { if (typeof v === 'object') { found++; if (v.at !== i || v.text !== 'at ' + i) print('lost', size, i); } else sum += v; });
  print(size, found, sum);
}
const holes = [, 1.5, null, undefined, true].concat(new Array(200)); holes[150] = ['kept']; churn(3000); print(holes[150][0], holes.length, 149 in holes);
// Tables: keys and values that nothing else refers to, with removed entries between them.
{
  const map = new Map(), set = new Set();
  for (let i = 0; i < 700; i++) { map.set('key ' + i, { i, list: [i] }); set.add('member ' + i); map.set(i, i); }
  for (let i = 0; i < 700; i += 3) { map.delete('key ' + i); set.delete('member ' + i); }
  churn(4000);
  let sum = 0, wrong = 0;
  for (const [k, v] of map) { if (typeof v === 'object') { sum += v.list[0]; if (k !== 'key ' + v.i) wrong++; } else sum += v; }
  for (const s of set) if (!s.startsWith('member ')) wrong++;
  print(map.size, set.size, sum, wrong);
  const deep = new Map(); let m = deep; for (let i = 0; i < 300; i++) { const next = new Map([[{ i }, i]]); m.set('next', next); m = next; } churn(3000);
  let depth = 0; for (m = deep; m; m = m.get('next')) depth++; print(depth);
}
// `fill` past the elements that are there: holes, a part, objects, prototypes, and lists that must refuse.
{
  const o = { kept: 1 }, a = new Array(500).fill(o); churn(2000); print(a.length, a.every(x => x === o), 499 in a);
  const b = [1, 2, 3]; b.length = 10; b.fill(7, 2, 6); print(JSON.stringify(b), 6 in b, b.length);
  const c = [1, 2]; c.length = 400; c.fill('x', 5); print(c.indexOf('x'), 3 in c, c.length, c.lastIndexOf('x'));
  print(new Array(300).fill().every(x => x === undefined), new Array(5).fill(0, 5).length, 0 in new Array(5).fill(0, 5), [].fill(1).length);
  const grown = new Array(9000).fill(1.5); grown.push('end'); churn(2000); print(grown.length, grown[8999], grown[9000]);
  for (const make of [Object.freeze, Object.seal, Object.preventExtensions]) { const f = make(new Array(3)); try { f.fill(1); print('filled'); } catch (e) { print(e.name, 0 in f); } }
  const sorted = Array.from({ length: 600 }, (_, i) => (i * 7919) % 601); sorted.sort((x, y) => { churn(1); return x - y; }); print(sorted.every((x, i) => !i || sorted[i - 1] <= x));
  const spread = new Array(400); spread[3] = 'x'; const copy = [...spread]; print(copy.length, 399 in copy, copy[3]);
}
// Text with room at its end: whoever adds first gets the room, and nobody sees what others add.
{
  const base = 'some text '.repeat(600), one = base + 'one', two = base + 'two, longer than the first'; print(one.length, two.length, one.charCodeAt(6001), two.charCodeAt(6001), base.length);
  churn(3000); const three = one + '!'; print(three.slice(-5), one.slice(-5), two.slice(-5), base.slice(-5), base + 'one' === one);
  const kept = []; for (let i = 0; i < 40; i++) { const s = 'part '.repeat(1000 + i) + i; s.charCodeAt(5); kept.push(s.slice(100, 140), s.slice(-3)); } churn(3000); print(kept.join('|').length, kept[79], kept[78]);
  const wide = 'ab'.repeat(3000) + '\u0416'; print(wide.length, wide.charCodeAt(6000), wide.charCodeAt(5999), ('ab'.repeat(3000) + 'c' + '\u0416').slice(-3));
  const key = 'k'.repeat(5000), o = { [key]: 1 }; o['k'.repeat(4999) + 'k'] = 2; print(Object.keys(o).length, o[key], key === Object.keys(o)[0], 'xy'.repeat(2048).length, ('xy'.repeat(2047) + 'x').at(-1));
}
