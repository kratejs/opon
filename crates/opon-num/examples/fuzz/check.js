// The node side of the fuzzer: see main.rs.
"use strict";
const suite = process.argv[2];
const stats = new Map();
let shown = 0;

function tally(name, input, ours, node) {
  let s = stats.get(name);
  if (!s) stats.set(name, (s = { n: 0, bad: 0 }));
  s.bad++;
  if (shown++ < 40 && s.bad <= 4) console.log(`  ${name} ${input}: ours ${ours}, node ${node}`);
}
function count(name, n) {
  let s = stats.get(name);
  if (!s) stats.set(name, (s = { n: 0, bad: 0 }));
  s.n += n;
}
function finish() {
  let total = 0, bad = 0;
  for (const [name, s] of stats) {
    total += s.n;
    bad += s.bad;
    if (s.bad) console.log(`${name}: ${s.bad} of ${s.n} differ`);
  }
  console.log(`${suite}: ${total} cases, ${bad} differ`);
  process.exitCode = bad ? 1 : 0;
}

// Math: binary blocks, compared bit by bit.
function mathChecker() {
  const u8c = new Uint8ClampedArray(1), i8 = new Int8Array(1), u16 = new Uint16Array(1);
  const compiled = new Map();
  return (head, a, b, r) => {
    const name = head.toString("latin1").trim();
    let f = compiled.get(name);
    if (!f) {
      const body = name[0] === "%" ? name.slice(1) : "Math." + name;
      f = new Function("u8c", "i8", "u16", `return (A,B,O)=>{for(let i=0;i<A.length;i++){const a=A[i],b=B[i];O[i]=${body}}}`)(u8c, i8, u16);
      compiled.set(name, f);
    }
    const o = new Float64Array(a.length);
    f(a, b, o);
    count(name, a.length);
    const x = new BigUint64Array(r.buffer), y = new BigUint64Array(o.buffer);
    for (let i = 0; i < a.length; i++)
      if (x[i] !== y[i] && !(r[i] !== r[i] && o[i] !== o[i])) tally(name, `${a[i]}, ${b[i]}`, r[i], o[i]);
  };
}

if (suite === "math") {
  const check = mathChecker();
  let chunks = [], have = 0, need = 48, n = -1, head;
  process.stdin.on("data", (c) => {
    chunks.push(c);
    have += c.length;
    while (have >= need) {
      const all = Buffer.concat(chunks);
      const part = all.subarray(0, need);
      const rest = all.subarray(need);
      chunks = [rest];
      have = rest.length;
      if (n < 0) {
        head = Buffer.from(part.subarray(0, 40));
        n = Number(part.readBigUInt64LE(40));
        need = n * 24;
      } else {
        const copy = (k) => { const f = new Float64Array(n); Buffer.from(f.buffer).set(part.subarray(k * n * 8, (k + 1) * n * 8)); return f; };
        check(head, copy(0), copy(1), copy(2));
        n = -1;
        need = 48;
      }
    }
  });
  process.stdin.on("end", finish);
}

// Everything else: lines of tab-separated name, arguments and result.
const f64 = new Float64Array(1), u64 = new BigUint64Array(f64.buffer);
const double = (hex) => ((u64[0] = BigInt("0x" + hex)), f64[0]);
const bits = (x) => ((f64[0] = x), x !== x ? "7ff8000000000000" : u64[0].toString(16));
const big = (hex) => (hex[0] === "-" ? -BigInt("0x" + hex.slice(1)) : BigInt("0x" + hex));
const guard = (f) => (a, b) => {
  try {
    return f(big(a), big(b)).toString(16);
  } catch (e) {
    if (/zero/.test(e.message)) return "DivisionByZero";
    return "TooBig";
  }
};

// V8 rounds other radices more than once: compute the exact value instead.
function exactParseInt(s, radix) {
  let v = parseInt(s, radix);
  const r = radix || (/^\s*[+-]?0[xX]/.test(s) ? 16 : 10);
  if (Math.abs(v) < 2 ** 53 || r === 10 || (r & (r - 1)) === 0 || v !== v) return v;
  let n = 0n;
  const t = s.trim().replace(/^[+-]/, "");
  for (const c of t) {
    const d = parseInt(c, 36);
    if (!(d < r)) break;
    n = n * BigInt(r) + BigInt(d);
  }
  return Math.sign(v) * Number(n);
}

// The exact sum of doubles, rounded once, by way of BigInt.
function exactSum(xs) {
  if (xs.every((x) => Object.is(x, -0))) return -0;
  let sum = 0n;
  for (const x of xs) {
    f64[0] = Math.abs(x);
    const e = u64[0] >> 52n, m = u64[0] & 0xfffffffffffffn;
    const v = e ? (m | (1n << 52n)) << (e - 1n) : m;
    sum += x < 0 ? -v : v;
  }
  const negative = sum < 0n;
  if (negative) sum = -sum;
  // In units of 2^-1074; keep 53 bits, half to even.
  let e = BigInt(Math.max(0, sum.toString(2).length - 53));
  let m = sum >> e;
  const twice = (sum - (m << e)) * 2n, unit = 1n << e;
  if (e > 0n && (twice > unit || (twice === unit && m & 1n))) m++;
  if (m === 1n << 53n) (m >>= 1n), e++;
  if (e > 2045n) return negative ? -Infinity : Infinity;
  u64[0] = m >> 52n ? ((e + 1n) << 52n) | (m & 0xfffffffffffffn) : m;
  return negative ? -f64[0] : f64[0];
}

const checks = {
  sum: (v) => bits(exactSum(v.split(" ").map(double))),
  string: (x) => String(double(x)),
  fixed: (x, d) => double(x).toFixed(+d),
  exponential: (x, d) => double(x).toExponential(+d),
  precision: (x, d) => double(x).toPrecision(+d),
  shortest: (x) => double(x).toExponential(),
  radix: (x, r) => double(x).toString(+r),
  Number: (s) => bits(Number(JSON.parse(s))),
  parseFloat: (s) => bits(parseFloat(JSON.parse(s))),
  parseInt: (s, r) => bits(exactParseInt(JSON.parse(s), +r)),
  canonical: (s) => {
    s = JSON.parse(s);
    if (s === "-0") return bits(-0);
    return String(Number(s)) === s ? bits(Number(s)) : "none";
  },
  index: (s) => {
    s = JSON.parse(s);
    return String(s >>> 0) === s && s >>> 0 !== 0xffffffff ? s : "none";
  },
  "+": guard((a, b) => a + b),
  "-": guard((a, b) => a - b),
  "*": guard((a, b) => a * b),
  "*self": guard((a) => a * a),
  "/": guard((a, b) => a / b),
  "%": guard((a, b) => a % b),
  "&": guard((a, b) => a & b),
  "|": guard((a, b) => a | b),
  "^": guard((a, b) => a ^ b),
  "~": guard((a) => ~a),
  "<<": guard((a, b) => a << b),
  ">>": guard((a, b) => a >> b),
  "**": guard((a, b) => a ** b),
  asIntN: guard((a, b) => BigInt.asIntN(Number(b), a)),
  asUintN: guard((a, b) => BigInt.asUintN(Number(b), a)),
  toNumber: (a) => bits(Number(big(a))),
  compare: (a, x) => {
    const n = big(a), y = double(x);
    return String(n < y ? -1 : n > y ? 1 : n == y ? 0 : 9);
  },
  fromNumber: (_, x) => {
    try {
      return BigInt(double(x)).toString(16);
    } catch {
      return "none";
    }
  },
  toString: (a, r, ours) => {
    if (suite !== "date-local") return big(a).toString(+r);
    const s = String(new Date(+a));
    // V8 names other times after a year between 1970 and 2037.
    return a >= 0 && a < 2 ** 31 * 1000 ? s : s.replace(/\(.*/, ours.slice(ours.indexOf("(")));
  },
  iso: (t) => new Date(+t).toISOString(),
  utc: (t) => new Date(+t).toUTCString(),
  "Date.UTC": (v) => bits(Date.UTC(...v.split(" ").map(double))),
  "Date.parse": (s) => bits(Date.parse(JSON.parse(s))),
  zone: (name) => ((process.env.TZ = zone = name), "ok"),
  // Through fields, since getTimezoneOffset is in minutes in V8.
  offset: (t) => {
    const d = new Date(+t);
    return String(fields(d).getTime() - t);
  },
  fromLocal: (l) => {
    return String(localTime(new Date(+l)));
  },
};
let zone = "";
// A UTC date showing the local fields of `d`.
function fields(d) {
  const u = new Date(0);
  u.setUTCFullYear(d.getFullYear(), d.getMonth(), d.getDate());
  u.setUTCHours(d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds());
  return u;
}
// The instant whose local fields are the UTC fields of `u`.
function localTime(u) {
  const y = u.getUTCFullYear();
  const f = [u.getUTCMonth(), u.getUTCDate(), u.getUTCHours(), u.getUTCMinutes(), u.getUTCSeconds(), u.getUTCMilliseconds()];
  // The constructor moves years 0 to 99.
  if (y >= 0 && y <= 99) return "skip";
  return new Date(y, ...f).getTime();
}

if (suite !== "math") {
  let rest = "";
  process.stdin.setEncoding("utf8");
  process.stdin.on("data", (chunk) => {
    const lines = (rest + chunk).split("\n");
    rest = lines.pop();
    for (const line of lines) {
      const f = line.split("\t");
      const ours = f.pop();
      const node = Object.hasOwn(checks, f[0]) ? checks[f[0]](f[1], f[2], ours) : "no check";
      if (node === "skip" || (node === "NaN" && suite === "date-local")) continue;
      const name = f[0] + (zone && suite === "date-local" ? " " + zone : "");
      count(name, 1);
      if (ours !== node) tally(name, f.slice(1).join(" ").slice(0, 200), ours.slice(0, 200), String(node).slice(0, 200));
    }
  });
  process.stdin.on("end", finish);
}
