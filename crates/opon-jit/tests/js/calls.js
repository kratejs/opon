// Calls through call, apply, bind and spread from every tier.
function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e; } print(name + ": " + r); }
function rep(f) { let s = ""; for (let k = 0; k < 60; k++) s = f(k, s); return s; }
function sum(a, b, c) { return (this && this.v || 0) + a + (b === undefined ? 100 : b) + (c === undefined ? 1000 : c); }
const O = { v: 5 };
t("call", () => rep(k => sum.call(O, k, 1) + sum.call(null, k, 1, 2, 3) + "," + sum.call(O, k)));
t("callnone", () => rep(k => { function f() { "use strict"; return [this, arguments.length].join(); } return f.call() + f.call(1) + f.apply() + f.apply(k); }));
t("apply", () => rep(k => sum.apply(O, [k, 1, 2]) + "," + sum.apply(O, [k]) + "," + sum.apply(O, { length: 2, 0: k, 1: 7 }) + "," + sum.apply(O, [k, , 3]) + "," + sum.apply(O, null)));
t("bind", () => { const b = sum.bind(O, 1), c = b.bind(null, 2), d = Function.prototype.call.bind(sum, O); return rep(k => b(k) + "," + c(k) + "," + d(k, 2, 3) + "," + b.call({ v: 9 }, k) + "," + b.apply(0, [k, 4])); });
t("spread", () => rep(k => { const a = [k, 2]; return sum(...a) + "," + sum(...a, 3) + "," + sum(0, ...a) + "," + Math.max(...a, 9) + "," + O.constructor.keys(...[a]); }));
t("spreaddelta", () => { const o = { v: 1, f(...r) { return this.v + r.join("|"); } }; return rep(k => o.f(...[k, 1], ...[], ...new Set([k, 3])) + o.f(...[])); });
t("callcall", () => rep(k => Function.prototype.call.call(sum, O, k, 2, 3) + "," + Function.prototype.call.apply(sum, [O, k, 2, 3]) + "," + Function.prototype.apply.call(sum, O, [k, 2, 3])));
t("notfn", () => rep(k => { let s = ""; for (const f of [() => ({}).x.call(1), () => Function.prototype.call.call(3, 4), () => Function.prototype.apply.call({}, 1, []), () => sum.apply(O, 5), () => (void 0)(...[1])]) try { s += f(); } catch (e) { s += e.constructor.name + ";"; } return s; }));
t("ctorcall", () => { class A { } const B = A.bind(null); return rep(k => { let s = ""; for (const f of [() => A.call(null), () => B(), () => A(...[1])]) try { s += f(); } catch (e) { s += e.message + ";"; } return s + (new B instanceof A); }); });
t("throws", () => { function th(x) { if (x % 3 === 0) throw new Error("t" + x); return x; } return rep((k, s) => { try { return th.call(null, k) + th.apply(null, [k + 1]) + th(...[k + 2]); } catch (e) { return s + e.message; } }); });
t("args", () => rep(k => { function f() { let s = 0; for (let i = 0; i < arguments.length; i++) s += arguments[i]; arguments[0] = 9; return s + "/" + arguments[0] + arguments.length; } return f(k, 1) + f.call(0, 1, 2, 3) + f.apply(0, [k, k]) + f(...[1, k]); }));
t("mapped", () => rep(k => { function f(a, b) { a = 7; arguments[1] = 8; return a + "," + b + "," + arguments[0] + arguments[1] + arguments.length; } return f(k) + f(k, 2) + f.apply(null, [1, 2, 3]); }));
t("rest", () => rep(k => { function f(a, ...r) { r.push(a); return r.length + ":" + r; } return f() + f(k) + f(k, 1, 2) + f.apply(0, [1, 2, 3, 4]) + f(...[k, k]); }));
t("many", () => { const big = Array.from({ length: 5000 }, (_, i) => i); function f(...r) { return r.length + r[r.length - 1]; } return rep(k => f(...big) + f.apply(null, big) + Math.max.apply(null, big)); });
t("toomany", () => { const big = Array(3e6).fill(1); function f(...r) { return r.length; } let s = ""; for (const g of [() => f(...big), () => f.apply(null, big)]) try { s += typeof g(); } catch (e) { s += e.constructor.name; } return s.length > 5; });
t("recursive", () => { function f(n) { return n ? f.call(this, n - 1) + 1 : 0; } function g(n) { return n ? g.apply(null, [n - 1]) + 1 : 0; } function h(n) { return n ? h(...[n - 1]) + 1 : 0; } return rep(() => f(200) + g(200) + h(200)); });
t("overflow", () => { let s = ""; const b = { f: null }; function f() { return f.call(1); } function g() { return g(...[1]); } b.f = function () { return h(); }; const h = b.f.bind(b); for (const x of [f, g, h]) try { x(); } catch (e) { s += e.constructor.name; } return s; });
t("async", () => { async function a(x) { return x; } function* g(x) { yield x; } return rep(k => (a.call(0, k) instanceof Promise) + "" + [...g.call(0, k)] + [...g(...[k])] + g.apply(0, [k]).next().value); });
t("evalspread", () => { let q = 3; return rep(k => eval(...["q + " + k])); });
t("getargs", () => rep(k => { const o = { get length() { return 2; }, get 0() { return k; }, get 1() { return 5; } }; return sum.apply(O, o); }));
t("mixedadd", () => rep(k => { const v = [k, "a", null, undefined, true, 1.5, { valueOf() { return k; } }, 2147483647]; let s = ""; for (const x of v) s += (x + 1) + "|" + ("" + x) + "|" + (x + x) + ";"; return s; }));
t("tokey", () => rep(k => { const o = {}, a = [1, 2, 3]; for (const x of [0, -1, "a", 1.5, null, true, -0, "2", Symbol.iterator, { toString() { return "ts"; } }]) { o[x] = 0; o[x] += k; o[x]++; a[x] += 1; } return JSON.stringify(o) + JSON.stringify(a) + Object.keys(a) + o[Symbol.iterator]; }));
t("tokeyerr", () => rep(k => { let s = ""; for (const o of [null, undefined, 5, "s"]) try { o[k] += 1; s += "ok"; } catch (e) { s += e.constructor.name; } return s; }));
t("operators", () => { class P { static [Symbol.hasInstance](x) { return x === 1; } } class Q { } const q = new Q; return rep(k => [1 instanceof P, q instanceof Q, "a" in { a: 1 }, k in [1, 2, 3], `${k}-${null}-${q}-${1.5}`].join() + (() => { try { return 1 in 2; } catch (e) { return e.constructor.name; } })()); });
t("overflowadd", () => rep(k => { const a = new Int32Array(4), b = [2147483640]; let s = 0; for (let i = 0; i < 90; i++) { a[i & 3] += i * 99999999; b[0] += 1; s += 100000000; s -= 3; } return a.join() + b + s + "," + -s; }));
