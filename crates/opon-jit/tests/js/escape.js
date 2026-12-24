function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e; } print(name + ": " + r); }
class V { constructor(x, y) { this.x = x; this.y = y; } add(o) { return new V(this.x + o.x, this.y + o.y); } mul(k) { return new V(this.x * k, this.y * k); } dot(o) { return this.x * o.x + this.y * o.y; } }
t("temp", () => { let s = 0; const d = new V(1, 2); for (let i = 0; i < 300; i++) s += new V(i, i + 1).add(d).mul(2).dot(d); return s; });
t("exitinside", () => { let s = 0; for (let i = 0; i < 300; i++) { const a = new V(i, i > 250 ? "z" : 1), b = a.add(a); s += (b.x + String(b.y)).length; } return s; });
t("overflow", () => { let s = 0; for (let i = 0; i < 300; i++) { const a = new V(0x7fffff00 + i, 1), b = a.add(a); s += b.x; } return s; });
t("keep", () => { const all = []; for (let i = 0; i < 300; i++) { const a = new V(i, -i); if (i % 50 === 49) all.push(a); a.x += 1; } return all.map(v => v.x + v.y).join(); });
t("branch", () => { let s = 0; for (let i = 0; i < 300; i++) { const a = new V(i, 1); if (i & 1) a.x = 5; else a.y = 7; s += a.x * a.y; } return s; });
t("addprop", () => { let s = 0; for (let i = 0; i < 300; i++) { const a = new V(i, 1); if (i & 1) a.z = 5; s += a.x + (a.z === undefined ? 100 : a.z); } return s; });
t("nested", () => { let s = 0; for (let i = 0; i < 300; i++) { const o = { p: { q: i, r: [i, i + 1] }, k: 1 }; o.p.q++; s += o.p.q + o.p.r[1] + o.p.r.length + o.k; if (i === 280) s += JSON.stringify(o).length; } return s; });
t("arr", () => { let s = 0; for (let i = 0; i < 300; i++) { const a = [i, 2, 3]; a[1] = i * 2; const [x, y] = a; s += x + y + a.length; if (i === 290) { a.push(9); s += a.join().length; } } return s; });
t("identity", () => { let c = 0; for (let i = 0; i < 300; i++) { const a = {}, b = {}, e = a; if (a === b) c += 1000; if (a === e) c++; if (a) c++; } return c; });
t("closure", () => { let s = 0; for (let i = 0; i < 300; i++) { let n = i; const f = () => { n += 2; return n; }; f(); s += f() + n; } return s; });
t("loopvar", () => { const fs = []; for (let i = 0; i < 5; i++) fs.push(() => i); let s = ""; for (let k = 0; k < 60; k++) s += fs[k % 5](); return s; });
t("innerloop", () => { let s = 0; for (let i = 0; i < 100; i++) { const a = new V(0, 0); for (let j = 0; j < 5; j++) { a.x += j; a.y = a.x * 2; } s += a.x + a.y; } return s; });
t("throwout", () => { let s = 0; for (let i = 0; i < 300; i++) { const a = new V(i, 1); try { if (i % 100 === 99) null.x; s += a.x; } catch (e) { s += a.y * 1000 + a.x; } } return s; });
t("tostr", () => { let s = 0; class T { constructor(v) { this.v = v; } valueOf() { return this.v; } } for (let i = 0; i < 300; i++) { const a = new T(i); s += a + 1; } return s; });
t("swap", () => { let s = 0; for (let i = 0; i < 300; i++) { let a = i, b = i * 2; [a, b] = [b, a]; s += a - b; } return s; });
t("sixprops", () => { let s = 0; for (let i = 0; i < 300; i++) { const o = { a: 1, b: 2, c: 3, d: 4, e: 5, f: i, g: 7 }; o.h = 8; s += o.f + o.h + o.g; } return s; });
t("phiobj", () => { let a = new V(0, 0); for (let i = 0; i < 300; i++) { a = i % 7 === 0 ? new V(a.x, i) : a.add(new V(1, 1)); } return a.x + "," + a.y; });
t("double", () => { let s = 0; for (let i = 0; i < 300; i++) { const a = new V(i / 3, 0.5); a.x = a.x * a.y; s += a.add(a).x; } return s.toFixed(6); });
t("selfref", () => { let s = 0; for (let i = 0; i < 300; i++) { const a = { n: i }; a.me = a; s += a.me.me.n; } return s; });
t("getset", () => { let s = 0; class G { constructor(v) { this._v = v; } get v() { return this._v; } set v(x) { this._v = x + 1; } } for (let i = 0; i < 300; i++) { const g = new G(i); g.v = g.v * 2; s += g.v; } return s; });

// Elements of a literal by a changing index, in a loop inside the one that makes it.
function literalLoop(a, b, n) { let s = 0; for (let i = 0; i < n; i++) { const xs = [a, b, i]; for (let k = 0; k < xs.length; k++) s += xs[k] * (k + 1); } return s; }
function literalMap(a, b) { let n = 0; for (let i = 0; i < 6; i++) n += [a, b].map(x => x === 1).length; return n; }
function literalReduce(a, b) { return [a, b, a].map(x => x + 1).filter(x => x > 1).reduce((x, y) => x + y, 0); }
function literalOne(a) { let s = 0; for (let i = 0; i < 5; i++) for (const x of [a, i]) s += x; return s; }
for (let i = 0; i < 60; i++) { const r = [literalLoop(1, i, 5), literalMap(1, i), literalReduce(i, 2.5), literalOne(i)]; if (i % 13 === 0) print(r.join()); }
