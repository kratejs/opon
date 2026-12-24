// What a loop writes to a scope or object that is never made, when the loop
// comes after another one: the code between them is in neither.
const list = [1, 2, 3, 4.5, 5];
function each(xs, f) { let r = 0; xs.forEach((x, i) => { r += +f(x, i) || 0; }); return r; }
function hosted() { for (let i = 0; i < 5; i++) {} return each(list, (x) => x); }
function scope(n) {
  for (let i = 0; i < 3; i++) {}
  let r = 0;
  const add = (x) => { r += x; };
  for (let i = 0; i < n; i++) add(i);
  return r;
}
function object(n) {
  let k = 0;
  while (k < 2) k++;
  const o = { sum: 0, last: -1 };
  for (let i = 0; i < n; i++) { o.sum += i; o.last = i; }
  return o.sum + o.last;
}
function nested(n) {
  let all = 0;
  for (let j = 0; j < 3; j++) {
    for (let i = 0; i < 2; i++) {}
    const o = { sum: j };
    for (let i = 0; i < n; i++) o.sum += i;
    for (let i = 0; i < 2; i++) all += o.sum;
  }
  return all;
}
function thrown(n) {
  for (let i = 0; i < 5; i++) {}
  const sum = each(list, (x) => x + n);
  if (sum > 20) throw new RangeError("big " + sum);
  return sum;
}
for (const f of [hosted, scope, object, nested, thrown]) {
  let out = "";
  for (let i = 0; i < 80; i++) { try { out += f(i % 6) + " "; } catch (e) { out += e.message + " "; } }
  print(f.name, out);
}
