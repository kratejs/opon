// Regular expressions that become machine code while they are in use.
const out = [];
const say = (...a) => out.push(a.map(x => JSON.stringify(x)).join(' '));

// The same results before, during and after the change, for both widths.
const subjects = ['2024-05-17', 'on 1999-12-31!', 'none', '', 'я 2001-01-02 я', '2024-05-1', '-2024-05-17-2025-06-18'];
const date = /(?<y>\d{4})-(?<m>\d\d)-(?<d>\d\d)(z)?/;
const seen = new Map();
for (let i = 0; i < 700; i++) {
  const s = subjects[i % subjects.length], m = date.exec(s);
  const text = m && JSON.stringify([...m, m.index, m.input === s, m.groups, Object.keys(m.groups), m.length]);
  if (!seen.has(s)) seen.set(s, text); else if (seen.get(s) !== text) say('changed', i, s, text);
  if (date.test(s) !== (m !== null) || s.search(date) !== (m ? m.index : -1)) say('differs', i, s);
}
say([...seen]);

// A back reference can tell starts in one run apart.
for (let i = 0; i < 300; i++) {
  const t = JSON.stringify([/(\w+) \1/.exec('abc bc'), /\b(\w+)\s+\1\b/i.exec('Paris in the the spring'), /(\d+)-\1/.exec('1123-23'), /(\w+)@\1/.exec('xyab@ab'), 'aab ab b b'.replace(/(\w+) \1/g, '<$1>')]);
  if (i === 0) say(t); else if (out.at(-1) !== JSON.stringify(t)) { say('reference', i, t); break; }
}

// lastIndex, with and without a match, sticky and global.
for (const flags of ['g', 'y', 'gy', '']) {
  const r = new RegExp('a(b)?', flags), log = [];
  for (let i = 0; i < 400; i++) {
    const m = r.exec('abaxab'); const now = [m && m[0], m && m[1], m && m.index, r.lastIndex].join();
    if (i < 8) log.push(now); else if (log[i % 4 + (flags ? 4 : 0)] === undefined) say('?');
    if (i % 50 === 49) r.lastIndex = i % 7;
  }
  say(flags, log);
}
const frozen = Object.freeze(/a/g);
for (let i = 0; i < 300; i++) { let e; try { frozen.test('ba'); } catch (x) { e = x.constructor.name; } if (e !== 'TypeError') { say('no error', i); break; } }

// Splitting: empty matches, matches at both ends, captures, limits.
const splits = [['', /a*/], ['', /b/], ['abc', /(?:)/], ['aXbXc', /X/], ['XaX', /X/], ['a1b2c', /(\d)/], ['a,b,c', /,/, 2], ['abc', /$/],
  ['abc', /^/], ['a\nb\n', /^/m], ['ab', /(x)?/], ['тест тест', /\s/], ['😀a😀', /(?:)/u], ['😀a😀', /(?:)/], ['aaa', /a/y], ['abc', /b|$/], ['a  b', /\s*/]];
for (let round = 0; round < 250; round++) for (const [s, r, n] of splits) {
  const t = JSON.stringify(s.split(r, n)); if (round === 0) { say(s, String(r), t); r.first = t; } else if (r.first !== t) { say('split changed', round, String(r), t); break; }
}
for (let i = 0; i < 300; i++) { 'a1b2'.split(/(\d)/); if (RegExp.$1 !== '2') { say('$1', i, RegExp.$1); break; } }
'x7y'.replace(/(\d)/, ''); 'abc'.split(/$/); say(RegExp.$1, RegExp.lastMatch, RegExp.leftContext);

// Replacing: every form of template, functions, expressions used and changed by the callback.
const words = 'the quick brown fox, the lazy dog; é ünï';
for (let round = 0; round < 200; round++) {
  const all = [words.replace(/\b(\w)(\w*)\b/g, '$2$1-$&'), words.replace(/(?<a>t)(?<b>h)/g, '$<b>$<a>$<c>|$0$3$$'), words.replace(/o/g, "[$`|$']").length,
    words.replace(/[aeiou]/g, ''), words.replace(/$/g, '.'), words.replace(/(?:)/g, '_'), words.replace(/zzz/g, 'y') === words, 'aaa'.replace(/a/g, 'я'), 'яaя'.replace(/a/g, 'b'),
    words.replace(/(\w)(x)?/g, (m, a, b, at, s) => (b === undefined ? '' : b) + at % 10), words.replace(/(?<v>[aeiou])/g, (...a) => a.at(-1).v.toUpperCase())];
  const t = JSON.stringify(all); if (round === 0) { say(all); words.t = t; globalThis.firstReplace = t; } else if (globalThis.firstReplace !== t) { say('replace changed', round, all); break; }
}
const outer = /(\w)(\d)/g;
for (let i = 0; i < 300; i++) {
  const t = 'a1b2c3'.replace(outer, (m, a, b) => { outer.lastIndex = 5; const inner = 'x9y8'.replace(outer, '$2$1'); outer.compile('(\\w)(\\d)', 'g'); return a + inner + 'q'.replace(/q/, b); });
  if (t !== 'a9x8y1b9x8y2c9x8y3') { say('callback', i, t); break; }
}
const changing = /a/g;
for (let i = 0; i < 400; i++) { if (i === 200) changing.compile('b', 'g'); const t = 'aabb'.replace(changing, 'c'); if (t !== (i < 200 ? 'ccbb' : 'aacc')) { say('compile', i, t); break; } }

// Results that are remembered must not be shared or go stale, and leave the same behind as the work would.
const kept = 'k1=v1;k2=v2;k3', semi = /;/g, pairs = /(k)(\d)/g;
for (let i = 0; i < 300; i++) {
  const p = kept.split(semi), m = kept.match(pairs), n = kept.match(/zz/g); semi.lastIndex = 3; pairs.lastIndex = 4;
  const t = [p.join('|'), m.join('|'), n, kept.replace(semi, i % 3 ? '+' : '-'), semi.lastIndex, RegExp.leftContext, kept.replace(pairs, '$2$1'), pairs.lastIndex, RegExp.$2].join();
  p[0] = 'spoilt'; p.length = 1; m.push(1); m[0] = 0;
  if (i < 2) say(t); else if (t !== `k1=v1|k2=v2|k3,k1|k2|k3,,k1=v1${i % 3 ? '+' : '-'}k2=v2${i % 3 ? '+' : '-'}k3,0,k1=v1;k2=v2,1k=v1;2k=v2;3k,0,3`) { say('remembered', i, t); break; }
  if (i === 150) semi.compile('=', 'g'), semi.compile(';', 'g');
}

// One replacement: at both ends, everything, nothing, and what it leaves behind, also when it is remembered.
const ends = [['', /x*/], ['a', /a/], ['  text of some length, so that parts are shared  ', /^\s+/], ['  text of some length, so that parts are shared  ', /\s+$/], ['abc', /b/], ['abc', /(?:)/], ['abc', /$/], ['abc', /z/], ['яяя text', /\s\w+$/], ['xaay', /(a)+/]];
for (let i = 0; i < 300; i++) for (const e of ends) {
  'before'.replace(/(b)(e)/, ''); const t = JSON.stringify([e[0].replace(e[1], ''), RegExp.lastMatch, RegExp.$1, RegExp.leftContext.length, e[0].replace(e[1], 'a'), e[0].replace(e[1], '[$&$1]'), e[1].lastIndex]);
  if (i === 0) say(String(e[1]), e.first = t); else if (t !== e.first) { say('one', i, String(e[1]), t); i = 300; break; }
}
for (let i = 0; i < 200; i++) { if (i === 100) Object.defineProperty(RegExp, 'more', { value: 1, configurable: true }); if (i === 150) delete RegExp.more; if ('a-b'.split(/-/).length !== 2) { say('species', i); break; } }
(typeof print === 'function' ? print : console.log)(out.join('\n'));
