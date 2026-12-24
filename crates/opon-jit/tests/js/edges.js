// Where processors differ: conversions out of range, NaN in branches, signs of zero, division, and constants and offsets
// of every size.
const show = (v) => (Object.is(v, -0) ? "-0" : String(v));
const doubles = [
  0, -0, 0.5, -0.5, 1, -1, 1.5, -1.5, 2147483647, 2147483648, 2147483648.5, -2147483648, -2147483649, 4294967295,
  4294967296, 4294967297.9, -4294967297.9, 2 ** 52 + 1, 2 ** 53, 2 ** 62, 2 ** 63, 2 ** 63 + 2 ** 11, -(2 ** 63),
  -(2 ** 63) - 2 ** 11, 2 ** 64, 2 ** 64 + 2 ** 12, 2 ** 83 + 2 ** 31, 1e300, -1e300, 5e-324, NaN, Infinity, -Infinity,
];
const ints = [0, 1, -1, 2, 3, 5, 7, 8, 9, 16, 255, 256, 4095, 4096, 4097, 65535, 65536, 1 << 24, 0x7ffffffe, 0x7fffffff, -2, -4095,
  -4096, -4097, -0x7fffffff, -0x80000000];

// Each is called many times with one sort of operand, so that it is compiled for that.
const each = (name, f, list) => {
  let out = [];
  for (let round = 0; round < 12; round++) {
    out = [];
    for (let i = 0; i < list.length; i++) out.push(show(f(list[i])));
  }
  print(name, out.join(" "));
};
const pairs = (name, f, list) => {
  let hash = 0, special = "";
  for (let round = 0; round < 3; round++) {
    hash = 0;
    special = "";
    for (const a of list) {
      for (const b of list) {
        const v = f(a, b);
        if (v !== v) hash = (hash * 31 + 7) | 0;
        else if (Object.is(v, -0)) hash = (hash * 31 + 11) | 0;
        else hash = (Math.imul(hash, 31) + (v | 0) + ((v / 4294967296) | 0)) | 0;
        if (v !== v) special += "n";
        else if (v === 0) special += Object.is(v, -0) ? "-" : "0";
      }
    }
  }
  print(name, hash, special.length > 300 ? special.length : special);
};

each("|0", (x) => x | 0, doubles);
each(">>>0", (x) => x >>> 0, doubles);
each("+.5|0", (x) => (x + 0.5) | 0, doubles);
each("~~*1.5", (x) => ~~(x * 1.5), doubles);
each("trunc", (x) => Math.trunc(x * 1.25), doubles);
each("floor", (x) => Math.floor(x + 0.25), doubles);
each("ceil", (x) => Math.ceil(x - 0.25), doubles);
each("abs", (x) => Math.abs(-x), doubles);
each("neg", (x) => -x, doubles);
each("neg int", (x) => -x, ints);
each("sqrt", (x) => Math.sqrt(x), doubles);
each("round", (x) => Math.round(x), doubles);
each("not", (x) => (x ? 1 : 0), doubles);
each("mask", (x) => (x & 5) + (x & 0xff00ff) + (x | 0x12345) + (x ^ 0x7fff0001), ints);
each("shifts", (x) => (x << 3) + (x >> 5) + (x >>> 7) + (x << 0) + (x >> 31) + (x << 33), ints);
each("add const", (x) => x + 4095 + 1 + 65537, ints);
each("sub const", (x) => x - 4097 - 32767, ints);
each("sub max", (x) => x - 1, ints);
each("mul const", (x) => x * 3 + x * 8 + x * -7 + x * 1000, ints);

pairs("add", (a, b) => a + b, ints);
pairs("sub", (a, b) => a - b, ints);
pairs("mul", (a, b) => a * b, ints);
pairs("div", (a, b) => a / b, ints);
pairs("mod", (a, b) => a % b, ints);
pairs("imul", (a, b) => Math.imul(a, b), ints);
pairs("shl", (a, b) => a << b, ints);
pairs("sar", (a, b) => a >> b, ints);
pairs("shr", (a, b) => a >>> b, ints);
pairs("div|0", (a, b) => (a / b) | 0, ints);
pairs("min", (a, b) => Math.min(a, b), ints);
pairs("max", (a, b) => Math.max(a, b), ints);
pairs("fmin", (a, b) => Math.min(a, b), doubles);
pairs("fmax", (a, b) => Math.max(a, b), doubles);
pairs("fmod", (a, b) => a % b, doubles);
pairs("fused?", (a, b) => a * b + a, doubles);
pairs("fused?-", (a, b) => a - b * b, [0.1, 0.2, 0.3, 1 / 3, 1e16, 1 + 2 ** -52, -(1 + 2 ** -52), 3.3e-9]);

// Every comparison, as a jump and as a value, taken and not.
const compared = (a, b) => {
  let s = 0;
  if (a < b) s |= 1;
  if (a <= b) s |= 2;
  if (a > b) s |= 4;
  if (a >= b) s |= 8;
  if (a === b) s |= 16;
  if (a !== b) s |= 32;
  if (!(a < b)) s |= 64;
  if (!(a <= b)) s |= 128;
  if (!(a > b)) s |= 256;
  if (!(a >= b)) s |= 512;
  if (a == b) s |= 1024;
  const x = a < b, y = a <= b, z = a > b, w = a >= b;
  return s * 16 + (x ? 1 : 0) + (y ? 2 : 0) + (z ? 4 : 0) + (w ? 8 : 0);
};
pairs("compare ints", compared, ints);
pairs("compare doubles", (a, b) => compared(a + 0.25, b + 0.25), doubles);
pairs("compare mixed", compared, [...doubles.slice(0, 12), NaN, ...ints.slice(0, 9)]);
each("with 0", (x) => (x < 0 ? 1 : 0) + (x <= 0 ? 2 : 0) + (x > 0 ? 4 : 0) + (x >= 0 ? 8 : 0) + (x === 0 ? 16 : 0), doubles);
each("int with 0", (x) => (x < 0 ? 1 : 0) + (x <= 0 ? 2 : 0) + (x > 0 ? 4 : 0) + (x >= 0 ? 8 : 0) + (x === 0 ? 16 : 0), ints);

// Memory of every width.
const loops = (T, values) => {
  const a = new T(values.length);
  let sum = 0;
  for (let round = 0; round < 20; round++) {
    for (let i = 0; i < a.length; i++) a[i] = values[i];
    sum = 0;
    for (let i = 0; i < a.length; i++) sum += a[i] === a[i] ? a[i] : 1;
  }
  print(T.name, show(sum), Array.from(a, show).join(" "));
};
for (const T of [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array]) {
  loops(T, doubles);
  loops(T, ints);
}

// Registers far from the start of the frame: past what one instruction reaches.
const many = 5000;
let text = "";
for (let i = 0; i < many; i++) text += `let v${i} = a + ${i};`;
text += `for (let i = 0; i < 60; i++) { v${many - 1} = (v${many - 1} + v0 * v${many >> 1}) | 0; v1 += v${many - 2} / 2; } return `;
text += `[v0, v1, v2, v${many - 1}, v${many - 2}].join()`;
const wide = new Function("a", text);
for (let i = 0; i < 3; i++) print("wide", wide(i));
