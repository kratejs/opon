// Generators resumed by for-of and next() from every tier, ended in every way.
function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e; } print(name + ": " + r); }
function* count(n) { for (let i = 0; i < n; i++) { const x = yield i; if (x) n += x; } return "end"; }
t("forof", () => { let s = 0; for (let k = 0; k < 60; k++) for (const x of count(7)) s += x; return s; });
t("next", () => { let s = ""; for (let k = 0; k < 40; k++) { const g = count(2); s = ""; let r, c = 0; while (!(r = g.next(k === 5 && ++c < 5 ? 1 : 0)).done) s += r.value; s += r.value + JSON.stringify(g.next()); } return s; });
t("throws", () => { function* g(n) { yield 1; if (n % 3 === 0) throw new Error("e" + n); yield 2; } let s = 0; for (let k = 0; k < 50; k++) try { for (const x of g(k)) s += x; } catch (e) { s += e.message.length * 100; } return s; });
t("nextthrows", () => { function* g() { yield 1; null.x; } let s = 0; for (let k = 0; k < 50; k++) { const i = g(); i.next(); try { i.next(); } catch (e) { s++; } s += i.next().done ? 10 : 0; } return s; });
t("finally", () => { let c = 0; function* g() { try { yield 1; yield 2; } finally { c++; yield 9; } } let s = 0; for (let k = 0; k < 50; k++) for (const x of g()) { s += x; if (k & 1) break; } return s + "," + c; });
t("delegate", () => { function* a() { const r = yield* count(3); yield r; yield* [7, 8]; } let s = ""; for (let k = 0; k < 40; k++) { s = ""; for (const x of a()) s += x + ","; const g = a(); let r; while (!(r = g.next()).done) s += r.value; } return s; });
t("rawthrows", () => { const it = { [Symbol.iterator]() { let i = 0; return { next() { i++; return { get value() { if (i === 3) throw "v"; return i; }, done: false }; } }; } }; function* a() { yield* it; } let s = ""; for (let k = 0; k < 40; k++) { s = ""; try { for (const x of a()) s += x; } catch (e) { s += e; } } return s; });
t("rawdone", () => { let n = 0; const it = { [Symbol.iterator]() { return { next() { n++; let c = 0; return { value: n, get done() { return ++c > 1; } }; } }; } }; function* a() { yield* it; } let s = 0; for (let k = 0; k < 40; k++) for (const x of a()) { s += x; if (s > 1e6) break; } return s; });
t("reenter", () => { let g; function* f() { try { for (const x of g) yield x; } catch (e) { yield e.constructor.name; } } let s = ""; for (let k = 0; k < 40; k++) { g = f(); s = ""; for (const x of g) s += x; } return s; });
t("nested", () => { function* tree(d) { if (d) { for (const x of tree(d - 1)) yield x; yield d; for (const x of tree(d - 1)) yield x; } } let s = ""; for (let k = 0; k < 20; k++) { s = ""; for (const x of tree(5)) s += x; } return s; });
t("args", () => { function* g(a, ...r) { yield arguments.length; yield r.length; a = yield a; yield arguments[1]; } let s = ""; for (let k = 0; k < 40; k++) { s = ""; for (const x of g(1, 2, 3)) s += x; } return s; });
t("scopes", () => { function* g() { for (let i = 0; i < 4; i++) yield () => i; } let s = 0; for (let k = 0; k < 40; k++) for (const f of g()) s += f(); return s; });
t("this", () => { const o = { v: 3, *g() { yield this.v; yield new.target === undefined; } }; let s = 0; for (let k = 0; k < 40; k++) for (const x of o.g()) s += +x; return s; });
t("patchednext", () => { const P = Object.getPrototypeOf(function* () {}).prototype, old = P.next; let s = 0; for (let k = 0; k < 60; k++) { if (k === 30) P.next = function (v) { s += 100; return old.call(this, v); }; for (const x of count(3)) s += x; } P.next = old; return s; });
t("borrowed", () => { const next = count(1).next; let s = 0; for (let k = 0; k < 40; k++) { const g = count(3); s += next.call(g).value + next.apply(g, [2]).value; try { next.call({}); } catch (e) { s += 5; } } return s; });
t("spread", () => { let s = 0; for (let k = 0; k < 40; k++) { s += [...count(4)].length + Math.max(...count(5)); const [a, b, ...c] = count(6); s += a + b + c.length; } return s; });
t("stack", () => { function* g() { yield new Error("x").stack.split("\n").length > 1; } let s = 0; for (let k = 0; k < 40; k++) { for (const x of g()) s += +x; s += +g().next().value; } return s; });
t("evalgen", () => { function* g(a) { yield eval("a + 1"); eval("var q = a"); yield q; } let s = 0; for (let k = 0; k < 20; k++) for (const x of g(k)) s += x; return s; });
const log = [];
async function sleepy(n) { let s = 0; for (let i = 0; i < n; i++) { s += await i; try { if (i % 7 === 3) await Promise.reject(new Error("r")); } catch (e) { s += 1000; } } return s; }
async function* ag(n) { for (let i = 0; i < n; i++) yield i; }
async function all() { for (let k = 0; k < 20; k++) log.push(await sleepy(20)); let s = 0; for (let k = 0; k < 20; k++) for await (const x of ag(5)) s += x; for await (const x of [1, Promise.resolve(2)]) s += x; return s; }
all().then(v => print("async: " + v + " " + log.join()), e => print("async threw " + e));
