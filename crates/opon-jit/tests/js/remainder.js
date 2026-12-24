// `x % constant`, whose instruction has the divisor in it, in all tiers.
const show = v => Object.is(v, -0) ? '-0' : typeof v === 'bigint' ? v + 'n' : String(v);
const seven = x => x % 7, one = x => x % 1, big = x => x % 32767, eight = x => x % 8, minus = x => x % -7, zero = x => x % 0, half = x => x % 0.5, wide = x => x % 32768, two = x => x % 2, three = x => x % 3, five = x => x % 5, top = x => x % 16384;
const all = { seven, one, big, eight, minus, zero, half, wide, two, three, five, top };
const inputs = [0, 1, 2, 3, 4, 5, -4, -5, 6.5, 6.0, 16383, 16384, '17', 6, 7, 8, 2147483647, -0, -1, -7, -8, -2147483648, 2147483648, 4294967295, 0.5, 7.5, -7.5, 1e300, NaN, Infinity, -Infinity, '15', 'x', '', null, undefined, true, [9], { valueOf: () => 20 }, 5n, Symbol.iterator];
const out = [];
for (const name in all) {
  const f = all[name];
  // Ints first, so that machine code expects them; then everything else.
  let sum = 0;
  for (let i = 0; i < 3000; i++) sum += f(i) || 0;
  const row = [show(sum)];
  for (const x of inputs) { let r; try { r = show(f(x)); } catch (e) { r = e.name; } row.push(r); }
  sum = 0;
  for (let i = 0; i < 3000; i++) sum += f(i - 1500) || 0;
  row.push(show(sum));
  out.push(name + ': ' + row.join(' '));
}
// The same register on both sides, and a place that sees doubles only after ints.
const own = (x, n) => { for (let i = 0; i < n; i++) { x = x * 5 + i; x = x % 7; } return x; }, mixed = []; for (let i = 0; i < 2000; i++) mixed.push(i < 1500 ? i : i < 1800 ? i + 0.25 : -i);
out.push(show(own(3, 3000)), show(own(-3, 1)), show(own(0.5, 9)), show(mixed.reduce((s, x) => s + x % 9 + x % 4, 0)), show(own(-8, 0)));
let order = '';
const ordered = { valueOf() { order += 'v'; return 11; } };
let y = ordered; y %= 4; out.push(show(y) + order);
const o = { n: 29 }; o.n %= 10; o['n'] %= 4; out.push(show(o.n));

// Every way out of `finally`.
function ways(how, inner) {
  let log = '';
  for (let i = 0; i < 3; i++) {
    l: {
      try {
        log += 'a';
        if (how === 0) continue;
        if (how === 1) break;
        if (how === 2) return log + 'r';
        if (how === 3) throw log + 't';
        if (how === 4) break l;
        log += 'n';
      } finally {
        log += 'f';
        if (inner === 1) break l;
        if (inner === 2) continue;
        if (inner === 3) return log + 'F';
      }
      log += 'e';
    }
    log += 'o';
  }
  return log;
}
for (let how = 0; how < 6; how++) for (let inner = 0; inner < 4; inner++) {
  let r; for (let i = 0; i < 300; i++) { try { r = ways(how, inner); } catch (e) { r = 'E' + e; } }
  out.push(how + '' + inner + r);
}
// What `return` has computed stays, whatever `finally` does to the variables.
const kept = x => { try { return x; } finally { x = 5; } };
const nested = x => { try { try { return x + 1; } finally { x = 10; } } finally { x++; try { throw x; } catch (e) { x = e; } } };
const failing = x => { try { return x.a.b; } catch (e) { return e.name; } finally { x = 1; } };
let t = 0; for (let i = 0; i < 2000; i++) t += kept(i) + nested(i); out.push(t, failing({}), failing({ a: { b: 3 } }));

// Updates of variables of an outer function, before they have a value and after.
function early(kind) {
  const f = [() => { v++; }, () => { v += 1; }, () => { v ??= 1; }, () => { v = 1; }, () => { --v; }, () => { c++; }, () => { c += 1; }, () => { c ||= 1; }, () => { c &&= 1; }][kind];
  const r = [];
  try { f(); r.push('ran'); } catch (e) { r.push(e.name); }
  let v = 5; const c = 7;
  for (let i = 0; i < 300; i++) try { f(); } catch (e) { if (!i) r.push(e.name); }
  return r + ' ' + v + ' ' + c;
}
for (let kind = 0; kind < 9; kind++) out.push(early(kind));
// Equality of strings that are not the same cell.
const parts = ['ab', 'abcdefgh', 'abcdefghi', 'x'.repeat(40), 'é', '\u0100b', ''];
let same = 0; for (let i = 0; i < 2000; i++) for (const a of parts) for (const b of parts) if ((a + '!').slice(0, -1) === b) same++;
out.push(same, 1n === 1n, 2n ** 70n === 2n ** 70n, '1' === 1, NaN === NaN, 0 === -0, null === undefined, Symbol.iterator === Symbol.iterator);
(typeof print === 'function' ? print : console.log)(out.join('\n'));
