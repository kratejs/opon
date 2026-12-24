// Built-ins that make primitives of primitives: slices whose length is known before they are made, methods of numbers, and calls that are the same
// in every round and so are made once.
const say = typeof print === 'function' ? print : console.log;
let hash = 0; const mix = s => { s = String(s); for (let i = 0; i < s.length; i++) hash = (hash * 31 + s.charCodeAt(i)) | 0; hash = (hash * 31 + s.length) | 0; };
const PLACES = [0, 1, 2, 5, 9, 10, 11, 100, -1, -2, -9, -10, -11, -100, 2147483647, -2147483648], TEXTS = ['', 'a', 'abcdefghij', 'the quick brown fox jumps over the lazy dog'.repeat(3), 'a\u4e2db\u00e9cdefgh', 'x'.repeat(9) + 'y'];
const slice = (s, a, b) => s.slice(a, b), sub = (s, a, b) => s.substring(a, b), one = (s, a) => s.slice(a), sub1 = (s, a) => s.substring(a), size = (s, a, b) => s.slice(a, b).length * 1000 + s.substring(a, b).length + s.slice(a).length;
let sum = 0; for (let r = 0; r < 12; r++) for (const s of TEXTS) for (const a of PLACES) { mix(one(s, a)); mix(sub1(s, a)); for (const b of PLACES) { mix(slice(s, a, b)); mix(sub(s, a, b)); sum = (sum * 3 + size(s, a, b)) | 0; } }
say('places', hash, sum);
hash = 0; for (let i = 0; i < 3000; i++) { const s = TEXTS[3]; mix(s.slice(i % 40, i % 40 + 5)); mix(s.slice(-(i % 9) - 1)); mix(s.substring(i % 30, i % 7)); if (s.slice(i % 50, i % 50 + 3) === 'the') hash++; } say('loops', hash);
const odd = [undefined, null, 1.5, -1.5, NaN, Infinity, -Infinity, '2', true, { valueOf: () => 3 }]; hash = 0; for (let i = 0; i < 1500; i++) { const v = i < 700 ? i % 12 : odd[i % odd.length]; mix(slice(TEXTS[2], v, 8)); mix(slice(TEXTS[2], 1, v)); mix(sub(TEXTS[2], v, 4)); mix(one(TEXTS[2], v)); } say('odd', hash);
const other = [[1, 2, 3, 4], new Uint8Array([1, 2, 3]), 'text']; hash = 0; for (let i = 0; i < 900; i++) mix(slice(i < 500 ? 'some text' : other[i % 3], 1, 3)); say('others', hash);
{ let kept = []; for (let i = 0; i < 500; i++) { const long = TEXTS[3].slice(i % 20, 100 - i % 20); if (i % 100 === 0) kept.push(long, long.slice(2, 50), long.length); } hash = 0; kept.forEach(mix); say('long', hash); }

// Numbers.
hash = 0; for (let k = -500; k < 3000; k++) { mix((k * 7).toString()); mix((k * 7919).toString(16)); mix((k * 0.37).toFixed(2)); mix((k / 8).toString()); mix((k | 0).toString(2)); mix(k.valueOf()); mix(String(k) + String(-k)); } say('numbers', hash);
Number.prototype.twice = function () { return this * 2; }; let twice = 0; for (let i = 0; i < 2000; i++) twice += i.twice() + (i / 2).twice(); say('own', twice);
const text = n => n.toString(); let r = ''; for (let i = 0; i < 900; i++) r = text(i); const was = Number.prototype.toString; Number.prototype.toString = function () { return 'patched'; }; r += text(5) + (7).toString(); Number.prototype.toString = was; r += text(6) + (7).toString(); say('patched', r);
Object.prototype.late = 'L'; let late = ''; for (let i = 0; i < 700; i++) late = i.late + (i.none === undefined); say('inherited', late); delete Object.prototype.late;

// The same call in every round, whose operands or whose function may change after all.
const same = (n, s) => { let t = 0; for (let k = 0; k < n; k++) t += '  ab c '.trim().length + s.toUpperCase().length + s.indexOf('b') + 'x'.repeat(3).length + parseInt('12px', 10) + s.padStart(6, '-').length; return t; };
let t = 0; for (let i = 0; i < 40; i++) t += same(200, i % 2 ? 'abc' : 'zz\u00dfb'); say('same', t);
const throwing = n => { let c = 0; for (let k = 0; k < n; k++) try { 'ab'.repeat(k > 90 ? -1 : 2).length; } catch (e) { c += e instanceof RangeError ? 1 : 100; } return c; }; say('throws', throwing(100), throwing(300));
const unused = n => { let c = 0; for (let k = 0; k < n; k++) try { 'ab'.repeat(-1); c = 1000; } catch { c++; } return c; }; say('unused', unused(400));
const change = () => { let u = ''; for (let k = 0; k < 600; k++) { u = ' ab '.trim(); if (k === 500) String.prototype.trim = () => 'other'; } return u; }; const trim = String.prototype.trim; say('changed', change()); String.prototype.trim = trim;
const calls = f => { let u = 0; for (let k = 0; k < 500; k++) { const s = ' const '.trim(); f(k); u += s.length + ' const '.trim().length; } return u; }; let called = 0; say('calls', calls(() => { called++; }), calls(k => { if (k % 9 === 0) called += [1, 2, 3].map(x => x + k).length; }), called);
