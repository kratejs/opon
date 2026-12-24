// What the short ways of regular expressions rely on, changed while they are in use; and their objects made larger.
const out = [];
const show = v => v === undefined ? 'undefined' : v === null ? 'null' : Array.isArray(v) ? '[' + v.map(show).join() + ']' + Object.keys(v).filter(k => isNaN(k)).map(k => k + ':' + show(v[k])).join()
  : typeof v === 'object' ? '{' + Object.entries(v).map(([k, x]) => k + ':' + show(x)).join() + '}' : JSON.stringify(v) ?? String(v);
const all = s => {
  const r = /(a)(b)?/g, t = [];
  const add = f => { let v; try { v = show(f()); } catch (e) { v = '!' + e.name; } t.push(v); };
  add(() => r.test(s)); add(() => r.lastIndex); add(() => r.exec(s)); add(() => s.match(r)); add(() => s.match(/(a)(b)?/)); add(() => s.search(r));
  add(() => s.replace(r, '<$1>')); add(() => s.replace(r, '-')); add(() => s.replaceAll(r, '+')); add(() => s.replace(r, (m, a, b) => m + b)); add(() => s.split(r)); add(() => s.split(/a/, 2));
  add(() => [...s.matchAll(r)]); add(() => r.lastIndex); add(() => RegExp.$1 + RegExp.lastMatch); add(() => /a/y.test(s)); add(() => r[Symbol.replace](s, 'z')); add(() => r[Symbol.matchAll](s).next().value);
  return t.join(' ');
};
const P = RegExp.prototype, normal = all('xabaab');
out.push(normal);
function during(name, change) {
  for (let i = 0; i < 8; i++) if (all('xabaab') !== normal) { out.push(name + ': not back to normal'); break; }
  const undo = change(); let first;
  for (let i = 0; i < 8; i++) { const t = all('xabaab'); first ??= t; if (t !== first) { out.push(name + ' changes at ' + i + ': ' + t); break; } }
  undo(); out.push(name + ': ' + first);
}
const patch = (o, key, get) => () => { const old = Object.getOwnPropertyDescriptor(o, key); Object.defineProperty(o, key, { ...old, ...get(old) }); return () => Object.defineProperty(o, key, old); };
during('nothing', () => () => {});
during('exec', patch(P, 'exec', old => ({ value(s) { const m = old.value.call(this, s); if (m) m[0] = m[0].toUpperCase(); return m; } })));
during('exec is null', patch(P, 'exec', () => ({ value: () => null })));
during('exec assigned', () => { const old = P.exec; P.exec = function (s) { return old.call(this, s + 'ab'); }; return () => { P.exec = old; }; });
during('flags', patch(P, 'flags', () => ({ get: () => '' })));
during('global', patch(P, 'global', () => ({ get: () => false })));
during('unicode', patch(P, 'unicode', () => ({ get: () => true })));
for (const name of ['replace', 'match', 'matchAll', 'search', 'split']) during(name, patch(P, Symbol[name], old => ({ value(s, ...a) { return [name, typeof old.value.call(this, s, ...a)]; } })));
during('constructor', () => { const old = P.constructor; P.constructor = function (r, f) { return new old('b', f); }; P.constructor[Symbol.species] = P.constructor; return () => { P.constructor = old; }; });
during('species', patch(RegExp, Symbol.species, () => ({ get: () => function (r, f) { return new RegExp('ab', f); } })));
during('more methods', () => { P.extra = 1; P.other = 2; return () => { delete P.extra; delete P.other; }; });
during('indexed', () => { Array.prototype[1] = 'proto'; return () => { delete Array.prototype[1]; }; });

// One object that is not like the others.
for (let i = 0; i < 30; i++) {
  const own = /a/g; own.exec = () => ({ index: 1, 0: 'own', length: 1 }); let n = 0; own[Symbol.split] = undefined;
  class Sub extends RegExp { exec(s) { n++; return super.exec(s); } }
  const sub = new Sub('a', 'g'), index = /a/g, log = []; index.lastIndex = { valueOf() { log.push('valueOf'); return 1; } };
  const t = show([own.test('zzz'), sub.test('ab'), 'aab'.replace(sub, 'c'), n, index.exec('aab').index, log, index.lastIndex, 'aab'.split(sub)]);
  if (i === 0) out.push(t); else if (t !== out.at(-1)) { out.push('own ' + i + t); break; }
}

// More properties than there is room for in the cell, and fewer; kept while others are made.
const kept = [];
for (let i = 0; i < 120; i++) {
  const r = /(\w)(\d)?(?<n>-)?/g, m = r.exec('a1-' + i), few = /b/.exec('abc');
  r.one = i; r.two = [i]; r.three = 'x' + i; r.lastIndex = i;
  m.push('p' + i, i); m.extra = { i }; m.index = -i; m.more = 1; m.evenMore = [i]; few.length = 0; few.input = i; delete few.groups; few[9] = i;
  if (i % 3 === 0) { m.unshift(0); m.splice(1, 1); } if (i % 7 === 0) m.length = 2;
  kept.push([r, m, few]); if (kept.length > 50) kept.shift();
}
out.push(show(kept.filter((_, i) => i % 10 === 0).map(([r, m, few]) => [r.one, r.two, r.three, r.lastIndex, Object.keys(r).length, m, few, few.length])));
const wide = /(.)(.)(.)(.)(.)(.)(.)(.)(.)?(?<last>z)?/;
for (let i = 0; i < 100; i++) { const m = wide.exec('12345678' + i); if (m.length !== 11 || m[8] !== '8' || m[10] !== undefined || m.groups.last !== undefined || m.index !== 0) { out.push('wide' + i); break; } }
for (let i = 0; i < 100; i++) { const m = /(?<a>.)|(?<b>x)/d.exec('q'); if (show(m.indices) !== '[[0,1],[0,1],undefined]groups:{a:[0,1],b:undefined}') { out.push('indices' + i + show(m.indices)); break; } m.groups.c = 1; }
(typeof print === 'function' ? print : console.log)(out.join('\n'));
