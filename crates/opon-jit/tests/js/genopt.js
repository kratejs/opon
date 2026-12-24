// Generators resumed from optimized loops, also inlined ones, that end in unusual ways.
function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e; } print(name + ": " + r); }
function* count(n) { for (let i = 0; i < n; i++) yield i; }
t("hot", () => { let s = 0, d = 0.5; const o = { k: 3 }; for (const x of count(400)) { s += x * o.k; d += 0.25; } return s + "," + d; });
t("keeps", () => { let s = ""; for (let k = 0; k < 50; k++) { let a = "A", b; [b = "B"] = count(0); [a, b] = [a + k, b]; const [p, q = "Q", r] = count(k % 3); s = a + b + p + q + r; } return s; });
t("rawend", () => { let n = 0; const it = { [Symbol.iterator]() { let i = 0; return { next() { i++; let c = 0; return { value: i, get done() { return ++c > 1 && i > 20; } }; } }; } }; function* a() { yield* it; } let s = 0; for (let k = 0; k < 20; k++) { for (const x of a()) s += x; n++; } return s + "," + n; });
t("inlined", () => { function sum(g) { let s = 0; for (const x of g) s += x; return s; } let s = 0; for (let k = 0; k < 120; k++) s += sum(count(k % 7)) + sum([k]); return s; });
t("inlinedthrow", () => { function* g(n) { yield 1; if (n % 4 === 0) throw n; yield 2; } function sum(g) { let s = 0; for (const x of g) s += x; return s; } let s = 0; for (let k = 0; k < 120; k++) try { s += sum(g(k)); } catch (e) { s += e * 1000; } return s; });
t("next", () => { const g = count(300); let s = 0, r; while (!(r = g.next()).done) s += r.value; return s + "," + r.value + g.next().done; });
t("sends", () => { function* acc() { let t = 0; while (true) t += yield t; } const g = acc(); g.next(); let r; for (let k = 0; k < 300; k++) r = g.next(k).value; return r; });
t("manykinds", () => { const all = [count(5), [1, 2], new Set([3, 4]), "xy", new Map([[1, 2]]), count(3)]; let s = ""; for (let k = 0; k < 90; k++) for (const x of k % 6 === 0 || k % 6 === 5 ? count(3) : all[k % 6]) s = s.slice(-40) + x; return s; });
t("closes", () => { let c = 0; function* g() { try { yield 1; yield 2; yield 3; } finally { c++; } } let s = 0; for (let k = 0; k < 90; k++) for (const x of g()) { if (x === 2 && k % 3) break; s += x; } return s + "," + c; });
t("deopt", () => { function* g(k) { yield k; yield k === 70 ? "s" : 2; yield k === 80 ? 1.5 : 3; } let s = 0; for (let k = 0; k < 90; k++) for (const x of g(k)) s += x; return s; });
t("zip", () => { const a = count(200), b = count(150); let s = 0; for (const x of a) { const r = b.next(); if (r.done) break; s += x * r.value; } return s; });
t("nestedgens", () => { function* m(g, f) { for (const x of g) yield f(x); } function* fl(g, f) { for (const x of g) if (f(x)) yield x; } let s = 0; for (const x of m(fl(m(count(300), x => x * 2), x => x % 3), x => x + 1)) s += x; return s; });
t("objs", () => { function* g(n) { for (let i = 0; i < n; i++) yield { i, s: "v" + i }; } let s = 0; for (const { i, s: v } of g(300)) s += i + v.length; return s; });
