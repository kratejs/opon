// Fast paths must notice every kind of patching. Evaluates to the failures.
const failures = [];
const eq = (a, b, what) => {
  a = JSON.stringify(a);
  b = JSON.stringify(b);
  if (a !== b) failures.push(what + ': ' + a + ' != ' + b);
};
const RP = RegExp.prototype;
const all = r => ['xay'.replace(r, '-'), 'xay'.split(r), 'xay'.match(r), 'xay'.search(r), r.test('xay'), [...'xay'.matchAll(new RegExp(r, 'g'))].length];
const base = all(/a/);
eq(base, ['x-y', ['x', 'y'], ['a'], 1, true, 1], 'base');
function patched(o, k, d, f) { const old = Object.getOwnPropertyDescriptor(o, k); Object.defineProperty(o, k, { configurable: true, ...d }); try { f(); } finally { if (old) Object.defineProperty(o, k, old); else delete o[k]; } eq(all(/a/), base, 'restored ' + String(k)); }
let n = 0; const exec = RP.exec;
patched(RP, 'exec', { value(s) { n++; return exec.call(this, s); }, writable: true }, () => { eq(all(/a/), base, 'exec'); eq(n >= 6, true, 'exec was called'); });
n = 0; RP.exec = function (s) { n++; return exec.call(this, s); }; /a/.test('a'); 'a'.replace(/a/, ''); RP.exec = exec; eq(n, 2, 'assigned exec');
n = 0; const flagsGet = Object.getOwnPropertyDescriptor(RP, 'flags').get;
patched(RP, 'flags', { get() { n++; return flagsGet.call(this); } }, () => { 'a'.replace(/a/g, ''); 'a'.split(/a/); 'a'.match(/a/g); }); eq(n, 3, 'flags');
n = 0; const globalGet = Object.getOwnPropertyDescriptor(RP, 'global').get;
patched(RP, 'global', { get() { n++; return globalGet.call(this); } }, () => { 'a'.replace(/a/g, ''); }); eq(n, 1, 'global');
patched(RP, Symbol.replace, { value: () => 'R' }, () => eq('a'.replace(/a/, ''), 'R', '@@replace'));
patched(RP, Symbol.split, { value: () => 'S' }, () => eq('a'.split(/a/), 'S', '@@split'));
patched(RP, Symbol.match, { value: () => 'M' }, () => eq('a'.match(/a/), 'M', '@@match'));
patched(RP, Symbol.search, { value: () => 'E' }, () => eq('a'.search(/a/), 'E', '@@search'));
n = 0; patched(RegExp, Symbol.species, { get() { n++; return this; } }, () => { 'a'.split(/a/); 'a'.split(/a/); }); eq(n, 2, 'species');
n = 0; patched(RP, 'constructor', { get() { n++; return RegExp; } }, () => { 'a'.split(/a/); }); eq(n, 1, 'constructor');
patched(RP, 'extra', { value: 1 }, () => eq(all(/a/), base, 'extra property'));
RP.more = 1; eq(all(/a/), base, 'more'); delete RP.more; eq(all(/a/), base, 'deleted more');
const own = /a/; own.exec = () => null; eq([own.test('a'), 'a'.replace(own, 'b')], [false, 'a'], 'own exec');
class Sub extends RegExp { exec(s) { n++; return super.exec(s); } } n = 0; new Sub('a').test('a'); 'a'.replace(new Sub('a'), ''); eq(n, 2, 'subclass'); eq(all(/a/), base, 'after subclass');
const fr = /a/g; Object.freeze(fr); try { fr.test('a'); eq(0, 1, 'frozen'); } catch (e) { eq(e.name, 'TypeError', 'frozen'); }
const li = /a/g; li.lastIndex = { valueOf() { n = 42; return 0; } }; li.test('a'); eq([n, li.lastIndex], [42, 1], 'lastIndex object');
const re = /a/; re.lastIndex = { valueOf() { re.compile('b'); return 0; } }; eq(re.exec('ab')[0], 'b', 'recompiled');
const lit = () => /x(y)?/g; const l1 = lit(); l1.lastIndex = 5; l1.p = 1; eq([lit().lastIndex, lit().p, lit() === l1], [0, undefined, false], 'literals are fresh');
eq('aXbX'.replace(/X/g, (m, i) => { /zz/.exec('zz'); return i; }), 'a1b3', 'nested exec');
eq('abab'.replace(/(a)(b)/g, (m, a, b) => 'q'.replace(/(q)/, '$1$1') + b + a), 'qqbaqqba', 'nested replace');
Object.setPrototypeOf(RP, { get zork() { return 1; } }); eq(all(/a/), base, 'proto of proto'); Object.setPrototypeOf(RP, Object.prototype);
const S = String.prototype[Symbol.iterator]; n = 0; String.prototype[Symbol.iterator] = function () { n++; return S.call(this); }; for (const c of 'ab'); [...'ab']; String.prototype[Symbol.iterator] = S; eq(n, 2, 'string iterator');
const IP = Object.getPrototypeOf(''[Symbol.iterator]()); const nx = IP.next; n = 0; IP.next = function () { n++; return nx.call(this); }; for (const c of 'ab'); IP.next = nx; eq(n, 3, 'string iterator next');
// Replacement templates.
eq('abc'.replace(/(b)/, "[$1$2$01$10$00$$$&$`$']"), 'a[b$2bb0$00$bac]c', 'numbers');
eq('abc'.replace(/(?<x>b)|(?<y>z)/g, '<$<x>$<y>$<z>$<x'), 'a<b$<xc', 'names');
eq('abc'.replace(/b/, '$<x>'), 'a$<x>c', 'no names');
eq('abc'.replace('b', '$1$&$'), 'a$1b$c', 'string pattern');
failures.join('\n');
