'use strict';
function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e + (e.stack ? e.stack.split("\n").slice(0, 4).map(l => l.trim().split(" ")[1]).join() : ""); } print(name + ": " + r); }
t("deep", () => { function f(n, a) { if (n === 0) return a; return f(n - 1, a + 1); } return f(300000, 0); });
t("mutual", () => { function e(n) { if (n === 0) return "even"; return o(n - 1); } function o(n) { if (n === 0) return "odd"; return e(n - 1); } return e(200001) + e(200000); });
t("more", () => { function g(a, b, c, d) { return [a, b, c, d].join(); } function f(a) { return g(a, a + 1, a + 2); } let s = ""; for (let i = 0; i < 40; i++) s = f(i); return s; });
t("fewer", () => { function g(a) { return a; } function f(a, b, c) { return g(c, b, a); } let s = 0; for (let i = 0; i < 40; i++) s += f(1, 2, i); return s; });
t("swap", () => { function g(a, b, n) { if (n === 0) return a * 10 + b; return g(b, a, n - 1); } let s = 0; for (let i = 0; i < 40; i++) s += g(1, 2, i); return s; });
t("native", () => { function f(a) { return Math.max(a, 5); } let s = 0; for (let i = 0; i < 40; i++) s += f(i); return s; });
t("poly", () => { const fs = [x => x + 1, x => x * 2, Math.abs, String, (function (x) { return this.k + x; }).bind({ k: 5 })]; function f(i, x) { return fs[i % 5](x); } let s = ""; for (let i = 0; i < 60; i++) s += f(i, -i) + ","; return s; });
t("throws", () => { function g(x) { if (x > 30) throw new Error("big"); return x; } function f(x) { return g(x + 1); } let s = 0; for (let i = 0; i < 40; i++) s += f(i); return s; });
t("intry", () => { function g(x) { if (x % 3 === 0) throw new Error("t"); return x; } function f(x) { try { return g(x); } catch (e) { return -1; } } let s = 0; for (let i = 0; i < 90; i++) s += f(i); return s; });
t("construct", () => { function g(x) { return { v: x }; } function F(x) { this.v = 0; return g(x); } function H(x) { this.v = x; return id(x); } function id(x) { return x; } let s = 0; for (let i = 0; i < 60; i++) s += new F(i).v + new H(i).v; return s; });
t("cb", () => { function g(x) { return x * 2; } let s = 0; for (let k = 0; k < 20; k++) s += [1, 2, 3, 4].map(x => g(x)).reduce((a, b) => { return add(a, b); }, 0); function add(a, b) { return a + b; } return s; });
t("this", () => { const o = { k: 3, f(x) { return this.g(x); }, g(x) { return this.k + x; } }; let s = 0; for (let i = 0; i < 60; i++) s += o.f(i); return s; });
t("args", () => { function g() { return arguments.length + arguments[0]; } function f(a, b) { return g(a, b, 1); } function h() { return f(arguments[0], 1); } let s = 0; for (let i = 0; i < 60; i++) s += f(i) + h(i, 2, 3); return s; });
t("gen", () => { function* g(n) { for (let i = 0; i < n; i++) yield i; } function f(n) { return g(n); } let s = 0; for (let i = 0; i < 30; i++) for (const x of f(5)) s += x; return s; });
t("vals", () => { function g(a, b) { return a + b; } function f(x) { const h = x * 0.5, k = x + "a"; return g(h, k); } let s = ""; for (let i = 0; i < 40; i++) s = f(i); return s; });
t("nest", () => { const a = x => x < 0 ? 0 : b(x - 1), b = x => c(x, 1), c = (x, y) => a(x - y); let s = 0; for (let i = 0; i < 60; i++) s += a(i) + 1; return s; });
t("class", () => { class C { constructor(k) { this.k = k; } a(x) { return this.b(x, 1); } b(x, y) { return this.c(x + y); } c(x) { return x * this.k; } } class D extends C { c(x) { return super.c(x) + 1; } } const o = [new C(2), new D(3)]; let s = 0; for (let i = 0; i < 100; i++) s += o[i & 1].a(i); return s; });
