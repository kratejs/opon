// Strings made of ints and strings, whose length is known before they are made: templates, `+`, String and toString.
const say = typeof print === 'function' ? print : console.log;
let hash = 0;
const mix = s => { for (let i = 0; i < s.length; i++) hash = (hash * 31 + s.charCodeAt(i)) | 0; hash = (hash * 31 + s.length) | 0; };
const EDGES = [0, 1, 9, 10, 11, 99, 100, 101, 999, 1000, 1001, 9999, 10000, 10001, 99999, 100000, 999999, 1000000, 9999999, 10000000, 99999999,
  100000000, 123456789, 999999999, 1000000000, 2147483647, -1, -9, -10, -99, -100, -12345678, -99999999, -100000000, -2147483647, -2147483648];

// Every way with every int, and their lengths alone.
function ways(n) { mix('k' + n); mix(n + 'k'); mix(`a${n}-b`); mix(`${n}`); mix(`${n},${n}`); mix('' + n); mix(String(n)); mix(n.toString()); mix(`<li id="${n}">`); }
function lengths(n) { return ('k' + n).length + 100 * `${n}:${n}`.length + 10000 * String(n).length + (n + '').length + `ab${n}cd${n}`.length; }
let sum = 0;
for (let r = 0; r < 40; r++) for (const n of EDGES) { ways(n); sum = (sum * 7 + lengths(n)) | 0; }
for (let n = -1200; n < 12000; n++) { sum = (sum * 7 + lengths(n)) | 0; mix('n' + n); }
say('ints', hash, sum);

// Multiplied and shifted ones, whose range is known otherwise.
hash = 0;
for (let k = 0; k < 4000; k++) { mix(`${k * 7}/${k & 15}`); mix('x' + (k % 10)); mix('y' + (k >>> 1) + 'z'); mix('m' + -k); mix((k * 65537 | 0) + '!'); }
say('ranges', hash);

// Every length around the ones where a cell gets larger, and a rope is made.
hash = 0;
const TEXTS = []; for (let i = 0; i <= 30; i++) TEXTS.push('abcdefghijklmnopqrstuvwxyz0123456789'.slice(0, i));
const first = (s, n) => `${s}${n}`, last = (s, n) => `${n}${s}`, middle = (s, n) => `${n}${s}${n}`, both = (s, t) => `${s}-${t}`, end = (s, n) => `${s}${n}#`;
const three = (s, n) => s + n + '--------', texts = (s, t, n) => `${s}${t}${n}`;
for (let r = 0; r < 12; r++) for (const s of TEXTS) for (const n of [7, 42, 1234, 12345678]) {
  mix(first(s, n)); mix(last(s, n)); mix(middle(s, n)); mix(end(s, n)); mix(three(s, n)); mix(both(s, TEXTS[n % 31])); mix(texts(s, TEXTS[n % 7], n));
}
say('lengths', hash);

// Short results are the strings that everybody shares, and all are equal to others with the same text.
let same = 0;
const pair = (s, n) => `${s}${n}`, seen = new Map([['5', 1], ['a5', 2], ['', 3]]);
for (let i = 0; i < 3000; i++) { const s = pair(i & 1 ? '' : 'a', 5); same += seen.get(s); if (s === (i & 1 ? '5' : 'a5')) same++; }
say('shared', same);

// Wide text, slices and ropes among the parts.
hash = 0;
const long = 'the quick brown fox jumps over the lazy dog '.repeat(4), parts = ['\u4e2d', 'a\u4e2db', long.slice(3, 40), long.slice(0, 5), 'left' + long, 'é', 'ü' + 1, 'q'];
let grown = ''; for (let i = 0; i < 20; i++) grown += 'ab';
parts.push(grown, grown + '\u4e2d', '');
for (let r = 0; r < 400; r++) for (const p of parts) { mix(first(p, r)); mix(end(p, r)); mix(both(p, parts[r % parts.length])); hash += `${p}${r}`.length; }
say('others', hash);

// Text that grows.
function grow(n) { let s = ''; for (let k = 0; k < n; k++) s += k; return s; }
function growBoth(n) { let s = ''; for (let k = 0; k < n; k++) { s += 'k' + k; s += k + ';'; } return s; }
function shrink(n) { let s = ''; for (let k = 0; k < n; k++) { s += k; if (s.length > 20) s = s.slice(5); } return s; }
hash = 0; for (let r = 0; r < 60; r++) { mix(grow(r * 5)); mix(growBoth(r)); mix(shrink(r * 3)); }
say('grown', hash);

// Parts that stop being what they were.
const seenTypes = v => `<${v}>`; hash = 0;
for (let i = 0; i < 6000; i++) mix(seenTypes(i < 3000 ? i : i % 7 === 0 ? i / 2 : i % 7 === 1 ? 'text' : i % 7 === 2 ? null : i % 7 === 3 ? undefined : i % 7 === 4 ? true : i));
for (const v of [-0, NaN, Infinity, 1e21, 0.1, 12n, [1, 2], { toString() { return 'own'; } }]) mix(seenTypes(v));
let error; try { seenTypes(Symbol('s')); } catch (e) { error = e.constructor.name; }
say('types', hash, error);
const half = (a, i) => { let n = 0; for (let k = 0; k < 50; k++) n += ('v' + a[(k + i) % a.length]).length; return n; };
let halves = 0; for (let i = 0; i < 300; i++) halves += half([1, 2, 3, 4], i); for (let i = 0; i < 300; i++) halves += half([1, 2.5, 'x', -0], i);
say('mixed', halves);

// Too long: only noticed when it is, and thrown even if only the length is asked for.
let huge = 'x'; while (huge.length < 2 ** 28) huge += huge;
const near = huge + huge.slice(0, 2 ** 28 - 30), tooLong = (s, n) => { try { return `${s}${n}`.length; } catch (e) { return e.constructor.name; } };
const tooLong2 = (s, t, n) => { try { return `${s}${t}${s}${t}${n}`.length; } catch (e) { return e.constructor.name; } };
const out = []; for (let i = 0; i < 2000; i++) { const r = tooLong(i % 100 === 99 ? near : 'ab', i % 100 === 99 ? 12345678 : i); if (i % 500 === 99) out.push(r); tooLong2('a', 'b', i); }
out.push(tooLong(near, 1), tooLong2(huge, huge, 1), tooLong2(huge, 'b', 1)); say('long', out.join());

// What is joined and not used, or used only where the code is left.
function rarely(n, stop) { let kept = 'none'; for (let i = 0; i < n; i++) { const s = 'id' + i + ':' + (i * 3); if (i === stop) kept = s; } return kept; }
function thrown(n) { let s = ''; try { for (let i = 0; i < n; i++) { s = `at ${i}`; if (i === n - 1) null.x; } } catch { return s; } }
const rare = []; for (let i = 0; i < 300; i++) { rare.push(rarely(60, i)); if (i % 50 === 0) rare.push(thrown(40 + i)); }
hash = 0; rare.forEach(mix); say('left', hash, rare[5], thrown(77));

// As keys.
const o = {}; for (let k = 0; k < 100; k++) o['k' + k] = k;
let found = 0; for (let k = 0; k < 5000; k++) found += o['k' + k % 100] + (o[`k${k % 130}`] ?? 1000);
const m = new Map(); for (let k = 0; k < 3000; k++) { const key = `${k % 50},${k % 7}`; m.set(key, (m.get(key) ?? 0) + 1); }
say('keys', found, m.size, [...m.keys()].slice(0, 4).join(' '));
// Nothing but numbers, of which one is the variable of the loop; and text on the right of what grows.
{ let s = '', t = '', u = 0; const pairs = () => { let r = ''; for (let i = 0x7ffffff0, k = 0; k < 14; i++, k++) r = `${i}${i}`; return r; }, two = n => { let r; for (let i = 0; i < n; i++) r = `${i}${n}` + `${n}${i}` + `${i}${i}${i}`; return r; }, left = n => { let r = ''; for (let i = 0; i < n; i++) r = i + r; return r; }, twice = n => { let r = 'a'; for (let i = 0; i < n; i++) r = r + i + i; return r; }, len = n => { let r = 0; for (let i = 0; i < n; i++) r += `${i}${i | 0}`.length + `${i & 7}${i}`.length; return r; };
  for (let i = 0; i < 60; i++) { s = pairs(); t = two(i + 1); u += left(i).length + twice(i).length + len(i); } say('numbers only', s, t, u, left(12), twice(12)); }
// Constants of two bytes for each character, which only Rust joins, in every place, and with what is Latin-1 before and after them.
{ const fs = [i => `€${i}`, i => `${i}€`, i => `a€b${i}c`, i => `é${i}€${i}`, i => '€' + i + '!', i => 'k' + i + '€', i => i + '𝒳' + i, i => `${'€'}${i}${'x'}`, i => `𝒳${i}${'x'.repeat(70)}`, (i, s) => `€${s}`, (i, s) => `${s}€${i}`, (i, s) => s + '€' + s, i => `€${i}`.length, i => ('ab' + i + '€').charCodeAt(2), i => { let r = ''; for (let k = 0; k < 9; k++) r += '€' + (i + k); return r; }, i => { let r = '€'; for (let k = 0; k < 9; k++) r = r + k; return r + i; }];
  for (const f of fs) { let r, h = 0; for (let i = 0; i < 400; i++) { r = f(i, i % 3 ? 'q' + i : 'é' + i); h = (h * 31 + String(r).length + (String(r).charCodeAt(i % 7) || 0)) | 0; } say('two bytes', r, h); } }
String.prototype.toString = null; Number.prototype.toString = function () { return 'patched'; };
let patched = ''; for (let i = 0; i < 2000; i++) { const n = i; if (i % 700 === 0) patched += `${n}` + n + n.toString() + String(n); }
say('patched', patched);
