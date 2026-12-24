// The arguments object and rest parameters: layout, sharing, changes.
function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e; } print(name + ": " + r); }
const show = a => Reflect.ownKeys(a).map(k => { const d = Object.getOwnPropertyDescriptor(a, k); return String(k) + ":" + (d.get ? "acc" + (d.get === d.set) : typeof d.value) + +d.enumerable + +d.configurable + +!!d.writable; }).join();
function sloppy(a, b) { return arguments; } function strict(a, b) { "use strict"; return arguments; } function dflt(a = 1) { return arguments; }
t("layout", () => { let s = ""; for (let k = 0; k < 60; k++) s = [sloppy(1, 2, 3), sloppy(), strict(1), strict(), dflt(4, 5)].map(show).join(" / "); return s; });
t("callee", () => { let s = ""; for (let k = 0; k < 60; k++) { s = String(sloppy().callee === sloppy); try { strict().callee; } catch (e) { s += e.constructor.name; } try { strict().callee = 1; } catch (e) { s += e.constructor.name; } } return s; });
t("independent", () => { const a = strict(1, 2), b = strict(3, 4); Object.defineProperty(a, "extra", { value: 1 }); a.length = 9; delete b[0]; b.length = 0; a[5] = 5; return show(a) + " / " + show(b) + " / " + show(strict(5, 6)) + a.length + b.length + strict(1).length; });
t("deleted", () => { const a = strict(1), b = sloppy(1); delete a.length; delete a[Symbol.iterator]; delete b.callee; return show(a) + " / " + show(b) + " / " + show(strict(1)) + " / " + show(sloppy(1)); });
t("sum", () => { function f() { "use strict"; let s = 0; for (let i = 0; i < arguments.length; i++) s += arguments[i]; return s; } let s = 0; for (let k = 0; k < 90; k++) s += f(k, 1, 2.5) + f(); return s; });
t("beyond", () => { function f() { "use strict"; return arguments[3] + "," + arguments[-1] + "," + arguments["0"] + "," + arguments[1.5]; } let s = ""; for (let k = 0; k < 60; k++) { if (k === 40) Object.prototype[3] = "P"; s = f(k, 2); } delete Object.prototype[3]; return s; });
t("getter", () => { function f() { "use strict"; Object.defineProperty(arguments, 0, { get() { return "g"; } }); delete arguments[1]; return arguments[0] + arguments[1] + arguments[2]; } let s = ""; for (let k = 0; k < 60; k++) s = f(1, 2, 3); return s; });
t("mapped", () => { function f(a, b) { a = "x"; arguments[1] = "y"; const s = arguments[0] + b; delete arguments[0]; a = "z"; return s + arguments[0] + a; } let s = ""; for (let k = 0; k < 60; k++) s = f(1, 2) + f(1); return s; });
t("iter", () => { function f() { return [...arguments].join() + Array.prototype.slice.call(arguments, 1).length; } let s = ""; for (let k = 0; k < 60; k++) s = f(k, 1, 2) + f(); return s; });
t("rest", () => { function f(a, ...r) { r.push(a); return r.join() + r.length; } let s = ""; for (let k = 0; k < 60; k++) s = f(k) + f(k, 1, 2) + f(); return s; });
t("proto", () => { const p = Object.getPrototypeOf(strict()); return (p === Object.prototype) + Object.prototype.toString.call(strict()) + Object.prototype.toString.call(sloppy(1)); });
