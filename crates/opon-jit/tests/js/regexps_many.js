// Regular expressions on long strings, and many of them.
const out = [];
const say = (...a) => out.push(a.map(x => JSON.stringify(x)).join(' '));

// Many matches and long strings, kept while the collector runs.
let long = ''; for (let i = 0; i < 3000; i++) long += 'key' + i + '=' + (i * 7919 % 1000) + (i % 5 ? '&' : '\n');
for (let i = 0; i < 12; i++) {
  const m = long.match(/\w+=\d+/g), l = long.split(/[&\n]/), e = [...long.matchAll(/(\w+)=(\d+)/g)];
  if (m.length !== 3000 || m[2999] !== 'key2999=81' || l.length !== 3001 || l[2999] !== m[2999] || e.length !== 3000 || e[1234][2] !== String(1234 * 7919 % 1000)) { say('long', i, m.length, l.length, e.length, m[2999]); break; }
}
say((long + 'я').match(/\d+/g).length, long.replace(/\d/g, '').length, long.lastIndexOf('key2999') === long.search(/key2999/));

// Catastrophic but finite, a deep backtrack stack, and lookbehind.
for (let i = 0; i < 30; i++) if (/^(?:a+)+$/.test('a'.repeat(18) + 'b') || !/^(?:a|b)*?c$/.test('ab'.repeat(3000) + 'c')) { say('deep', i); break; }
for (let i = 0; i < 300; i++) { const t = '1234567.891'.replace(/(?<!\.\d*)(\d)(?=(\d{3})+(?!\d))/g, '$1,'); if (t !== '1,234,567.891') { say('look', i, t); break; } }

// More expressions than are remembered, with groups of their own.
for (let i = 0; i < 900; i++) { const r = new RegExp(`x${i}(?<g${i % 9}>y)`); for (let k = 0; k < 2; k++) if (r.exec('ax' + i + 'y').groups['g' + i % 9] !== 'y') { say('many', i); i = 900; break; } }
(typeof print === 'function' ? print : console.log)(out.join('\n'));
