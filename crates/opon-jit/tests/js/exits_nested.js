function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e; } print(name + ": " + r); }
const run = g => { let o = ""; for (let j = 0; j < 12; j++) o += g([12345, 7][j & 1]) + " "; return o; };
t("a", () => run(c => { for (let k = 0; k < 8; k++) c = Math.max(c, 1); return c; }));
t("b", () => run(c => { for (let k = 0; k < 8; k++) c = Math.max(c, 1.5); return c; }));
t("c", () => run(c => { c = c + 0.5; for (let k = 0; k < 8; k++) c = Math.max(c, 1); return c; }));
t("d", () => run(c => { c = c + 0.5; for (let k = 0; k < 8; k++) c = Math.min(c, 1e9); return c; }));
t("e", () => run(c => { for (let k = 0; k < 8; k++) c = k > 9 ? 1 : Math.max(c, 1); return c; }));
t("f", () => run(c => { try { for (let k = 0; k < 8; k++) { c = Math.max(c, 1); nope; } } catch (e) {} return c; }));
t("g", () => run(c => { for (let k = 0; k < 8; k++) { switch (c) { case 2: c = 5; default: c = Math.max(c, 1); } } return c; }));
t("h", () => run(c => { try { for (let k = 0; k < 8; k++) { c = k > 9 ? 1 : Math.max(c, 1); nope; } } catch (e) {} if (c) {} else return "falsy" + c; return c; }));
