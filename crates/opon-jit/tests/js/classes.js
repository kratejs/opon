// Derived classes, fields and private methods, in constructors that get inlined.
function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e; } print(name + ": " + r); }
class P { constructor(x) { this.x = x; } }
class Q extends P { constructor(x) { super(x); this.y = 1; } }
class F extends P { f = this.x * 2; #p = 3; #m() { return this.#p; } constructor(x) { super(x); this.y = this.#m(); } }
class I extends F { } class J extends I { g = [this.f]; }
t("plain", () => { let s = 0; for (let i = 0; i < 200; i++) { const q = new Q(i); s += q.x + q.y; } return s; });
t("fields", () => { let s = 0; for (let i = 0; i < 200; i++) { const q = new F(i); s += q.x + q.y + q.f; } return s; });
t("implicit", () => { let s = ""; for (let i = 0; i < 120; i++) { const q = new J(i); s = JSON.stringify(q) + (q instanceof F); } return s; });
t("fresh", () => { let s = 0; for (let i = 0; i < 90; i++) { const C = i % 2 ? class extends P { z = i; } : class extends P { }; s += new C(1).z ?? 1000; } return s; });
t("duringdefinition", () => { let s = ""; function make(k) { class A extends P { static early = new A(k).late; late = k; #q = 1; static has(o) { return #q in o; } } return A; } for (let i = 0; i < 90; i++) { const A = make(i); s = A.early + "," + new A(2).late + A.has(new A(1)) + A.has({}); } return s; });
t("returns", () => { class R extends P { constructor(x) { super(x); if (x % 3 === 0) return { x: "o" }; } } let s = ""; for (let i = 0; i < 90; i++) s = s.slice(-30) + new R(i).x; return s; });
t("fieldthrows", () => { class T extends P { v = (() => { if (this.x % 5 === 0) throw new Error("f" + this.x); return 1; })(); } let s = 0; for (let i = 0; i < 90; i++) try { s += new T(i).v; } catch (e) { s += e.message.length * 100; } return s; });
t("twice", () => { class D extends P { constructor(b) { super(1); if (b) super(2); } } let s = ""; for (let i = 0; i < 60; i++) try { new D(i > 50); } catch (e) { s = e.constructor.name; } return s; });
t("beforesuper", () => { class D extends P { constructor(b) { if (b) this.q = 1; super(1); } } let s = ""; for (let i = 0; i < 60; i++) try { s += new D(i > 50).x; } catch (e) { s += e.constructor.name[0]; } return s; });
t("newtarget", () => { class N extends P { constructor(x) { super(new.target.name + x); } } class M extends N { } let s = ""; for (let i = 0; i < 90; i++) s = new N(i).x + new M(i).x + Reflect.construct(N, [1], Q).constructor.name; return s; });
t("reparented", () => { class Z extends P { constructor(x) { super(x); } } let s = 0; for (let i = 0; i < 120; i++) { if (i === 90) Object.setPrototypeOf(Z, class { constructor() { this.x = 1000; } }); s += new Z(1).x; } return s; });
