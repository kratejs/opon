// Many functions that stay alive, so that memory for code runs out where it is
// limited. Those with code and those without have to go on together.
const all = [];
let sum = 0;
for (let i = 0; i < 400; i++) {
  const f = new Function("a", "b", `
    let s = ${i};
    for (let k = 0; k < 4; k++) s = (s * 3 + a.x * k + b[k & 1]) | 0;
    a.y = s; b[0] = a.y - ${i & 7}; b[1] = String(s).length;
    return typeof s === "number" && s > ${i} ? s % 1000 : a.x + b.length;`);
  const a = { x: i, y: 0 }, b = [i, i / 2];
  for (let n = 0; n < 6; n++) sum = (sum + f(a, b)) | 0;
  all.push(f);
  if (i % 100 === 0) print(i, sum);
}
for (const f of all) sum = (sum + f({ x: 1, y: 2 }, [3, 4])) | 0;
print("sum", sum);
