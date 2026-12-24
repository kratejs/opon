// Functions whose jumps are longer than the short forms of ARM64 reach: 32 KB, 1 MB.
const make = (parts) => {
  let text = "let s = 0, t = 0.5; for (let i = 0; i < n; i++) { if (i === stop) break;";
  for (let i = 0; i < parts; i++) {
    text += `if (s > ${i * 1000}) { s = (s + o.a * ${i}) | 0; } else { s = (s ^ ${i}) + (o.b & i); t += s * 0.5; if (s === ${-i - 1}) continue; }`;
  }
  text += "} return s + ' ' + t;";
  return new Function("o", "n", "stop", text);
};
for (const [parts, rounds] of [[20, 40], [150, 40], [1200, 12], [2400, 6]]) {
  const f = make(parts);
  const o = { a: 3, b: 5 };
  for (let k = 0; k < 4; k++) print(parts, f(o, rounds, k === 3 ? 2 : -1));
  // Other types than it was compiled for, and an exception from the middle.
  print(parts, f({ a: 1.5, b: "7" }, 3, -1));
  let count = 0;
  const thrower = { get a() { if (++count > 5) throw new Error("far"); return count; }, b: 1 };
  try { print(parts, f(thrower, rounds, -1)); } catch (e) { print(parts, e.message, count); }
}
