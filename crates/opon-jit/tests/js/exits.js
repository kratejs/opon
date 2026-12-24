function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e; } print(name + ": " + r); }
let str = 'abcab'; function id(x) { return x; } function rest(a, ...r) { return r.length + a; } function dflt(a, b = a + 1) { return a + b; }
t("cmp1", () => { let o = ""; function g() { let c = 0; for (let i = 0x7ffffffa, k = 0; k < 8; i++, k++) { let v = i; if (dflt(0, v) > 100) c++; } return c; } for (let j = 0; j < 12; j++) o += g() + " "; return o; });
t("cmp2", () => { let o = ""; function g() { let c = 0; for (let i = 0x7ffffffa, k = 0; k < 8; i++, k++) { if (i > (-12 | str.charCodeAt(1))) c++; } return c; } for (let j = 0; j < 12; j++) o += g() + " "; return o; });
t("mul", () => { let o = ""; function g() { return (id(-1) * rest(10, 1, 2)) | str.charCodeAt(1); } for (let j = 0; j < 12; j++) o += g() + " "; return o; });
t("dflt", () => { let o = ""; function g(v) { return dflt(Math.floor(1 & 28), v); } for (let j = 0; j < 12; j++) o += g(0x7ffffffa + j) + " "; return o; });
t("maxc", () => { let o = ""; function g(c, q) { return (q > 5 ? Math.max(c, -100) : NaN); } for (let j = 0; j < 24; j++) o += g([12345, 7, 1, -1e9][j % 4], j) + " "; return o; });
t("loopmax", () => { let o = ""; function g(c) { for (let i = 0; i < 8; i++) { c = (i > -1 ? Math.max(c, -100) : NaN); } return c; } for (let j = 0; j < 24; j++) o += g([12345, 7, 1, -1e9][j % 4]) + " "; return o; });
t("sw", () => { let o = ""; function g(c) { for (let i = 0; i < 8; i++) { switch (c) { case 0: return 9; case 2: c = 5; default: c = Math.max(c, -100); } } return c; } for (let j = 0; j < 24; j++) o += g([12345, 7, 1, 2, 0, -1e9][j % 6]) + " "; return o; });
t("trybrk", () => { let o = ""; const ta = new Uint8Array(6); function g(a, c) { let b = 1; try { for (let i = 0; i < 8; i++) { c = Math.max(c, -100); b = ((a >>> 0) - ta[c]) + 1; } } catch (e) {} if (c) return b; return -b; } for (let j = 0; j < 24; j++) o += g(j, [12345, 7, 1, 2, 0, -1e9][j % 6]) + " "; return o; });
