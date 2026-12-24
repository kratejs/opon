// A closure or an object in a scope or object, neither of which has to be made.
// Writes to another scope make the compiler forget what is in this one, so the
// closure is read back: from then on it is used under another name.
(function () {
  let e1 = 0, e2 = 0, e3 = 0, e4 = 0;
  function closure(n) {
    let k = n;
    const f = (x) => { k--; return x + k; };
    const g = () => { let s = 0; for (let i = 0; i < 4; i++) { e1 = i; e2 = i; e3 = i; e4 = i; s += f(i); } return s; };
    return g() + k;
  }
  function after(n) {
    let k = n;
    const f = (x) => { k--; return x + k; };
    const g = () => { for (let i = 0; i < 4; i++) { e1 = i; e2 = i; e3 = i; e4 = i; } return f(1); };
    return g() + k;
  }
  function straight(n) {
    let k = n;
    const f = (x) => { k--; return x + k; };
    const g = () => { e1 = n; e2 = n; e3 = n; e4 = n; return f(1); };
    return g() + k;
  }
  function objects(n, o) {
    const inner = { v: n }, outer = { inner };
    for (let i = 0; i < 4; i++) { o.a = i; o.b = i; }
    const again = outer.inner;
    again.v++;
    return again.v + inner.v;
  }
  const o = { a: 0, b: 0 };
  for (const h of [closure, after, straight, objects]) {
    let out = "";
    for (let i = 0; i < 80; i++) out += h(i % 7, o) + " ";
    print(out);
  }
  print(e1, e2, e3, e4, o.a, o.b);
})();
