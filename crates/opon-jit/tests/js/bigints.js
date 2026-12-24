// BigInt operators around the edges of one and two limbs, against the same thing done with long numbers.
const say = typeof print === 'function' ? print : console.log;
const edge = [0n, 1n, 2n, 7n, 63n, 64n, 65n, 2n ** 31n, 2n ** 32n - 1n, 2n ** 53n, 2n ** 63n - 1n, 2n ** 63n, 2n ** 64n - 1n, 2n ** 64n, 2n ** 64n + 1n, 10n ** 19n, 10n ** 38n, 2n ** 127n, 2n ** 128n - 1n, 2n ** 128n, 3n ** 200n];
const all = [...edge, ...edge.map(x => -x)], ops = { '+': (a, b) => a + b, '-': (a, b) => a - b, '*': (a, b) => a * b, '/': (a, b) => a / b, '%': (a, b) => a % b, '&': (a, b) => a & b, '|': (a, b) => a | b, '^': (a, b) => a ^ b, '<<': (a, b) => a << b % 200n, '>>': (a, b) => a >> b % 200n };
const compare = (a, b) => [a < b, a <= b, a > b, a >= b, a == b, a === b].map(Number).join('');
for (const [name, f] of Object.entries(ops)) {
  let h = 0n, errors = 0; for (const a of all) for (const b of all) { try { const r = f(a, b); h = (h * 31n + r) % (2n ** 89n - 1n); if (typeof r !== 'bigint' || Object.is(r, -0)) say('odd', r); } catch (e) { errors++; } } say(name, h, errors);
}
let c = 0; for (const a of all) for (const b of all) c = (c * 31 + parseInt(compare(a, b), 2)) % 1000003; say('compare', c);
for (const a of all) {
  let x = a, y = a; x++; y--; say(a, -a, ~a, x, y, a.toString(16), String(a), BigInt(String(a)) === a, !a);
  say([1, 8, 31, 32, 53, 63, 64, 65, 127, 128, 200].map(n => BigInt.asUintN(n, a) + '/' + BigInt.asIntN(n, a)).join(' '));
}
say(BigInt.asUintN(0, 5n), BigInt.asIntN(0, 5n), BigInt(2 ** 53), BigInt(-(2 ** 53) - 2), BigInt(1e300) % 1000007n, BigInt(-0), BigInt(9007199254740991));
for (const bad of [() => 1n / 0n, () => 1n % 0n, () => 1n + 1, () => 2n ** -1n, () => 1n >>> 0n, () => +1n, () => BigInt(1.5), () => BigInt(NaN), () => BigInt('x'), () => 1n << (1n << 64n)]) try { say(bad()); } catch (e) { say(e.name); }
let f = 1n; for (let i = 1n; i <= 300n; i++) f *= i; say(f); for (let i = 300n; i > 0n; i--) f /= i; say(f);
let h = 0xcbf29ce484222325n; for (let i = 0; i < 2000; i++) h = BigInt.asUintN(64, (h ^ BigInt(i & 255)) * 0x100000001b3n); say(h);
let r = 1n, b = 0x1234567890abcdefn, e = (1n << 256n) - 1n; const m = (1n << 255n) - 19n; while (e > 0n) { if (e & 1n) r = r * b % m; b = b * b % m; e >>= 1n; } say(r);
{ // `asUintN` and `asIntN` from hot code: every width, and what is no width or no BigInt.
  const say = typeof print === 'function' ? print : console.log, u = (n, x) => BigInt.asUintN(n, x), s = (n, x) => BigInt.asIntN(n, x), t = f => { try { return String(f()); } catch (e) { return e.name; } }, out = [];
  const values = [0n, 1n, -1n, 127n, 128n, -128n, 2n ** 31n, -(2n ** 31n), 2n ** 63n, 2n ** 63n - 1n, -(2n ** 63n), 2n ** 64n, 2n ** 64n - 1n, -(2n ** 64n), 2n ** 200n + 5n, -(2n ** 200n) - 5n], widths = [0, 1, 7, 8, 31, 32, 33, 63, 64, 65, 128, 201, 2 ** 53 - 1, -1, 1.5, '8', null, undefined, NaN, 2 ** 53, 8n];
  for (let r = 0; r < 12; r++) for (const n of widths) { const row = values.map(x => t(() => u(n, x)) + ' ' + t(() => s(n, x))).join(); if (r === 11) out.push(row); } say(out.join('\n')); for (let r = 0; r < 300; r++) { const row = [5, '12', true, null, undefined, {}, [7], 1.5].map(x => t(() => u(8, x)) + t(() => s(8, x))).join(); if (r === 299) say(row, t(() => BigInt.asUintN()), t(() => BigInt.asUintN.call(5, 3, 9n)), t(() => (0, BigInt.asIntN)(3, 5n))); }
  let h = 0xcbf29ce484222325n, k = 1n; for (let i = 0; i < 2000; i++) { h = BigInt.asUintN(64, (h ^ BigInt(i & 255)) * 0x100000001b3n); k = BigInt.asIntN(64, k * 6364136223846793005n + 1442695040888963407n); } say(h, k);
}
