function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e; } print(name + ": " + r); }
const V = [-65536, 7, 65536, 1.5, 3, false, '12', -1, 1e-300, [1], NaN, -0, undefined, 0];
function id(x) { return x; } let str = 'abcab';
t("atan", () => { let o = ""; function g(b) { return Math.atan2((16 / id(b)), (b / 16)); } for (let i = 0; i < 90; i++) o += g(V[i % 14]) + " "; return o.length + o.slice(-300); });
t("and1", () => { let o = ""; function g(b) { let v = Math.atan2(16 / b, b / 16); return v & 1; } for (let i = 0; i < 90; i++) o += g(V[i % 14]) + " "; return o; });
t("divw", () => { let o = ""; function g(b) { return b / 16; } for (let i = 0; i < 90; i++) o += g(V[i % 14]) + " "; return o; });
t("andw", () => { let o = ""; function g(b) { return b & 7; } for (let i = 0; i < 90; i++) o += g(V[i % 14]) + " "; return o; });
t("cond", () => { let o = ""; function g(b) { if (b & 1) return 1; return 2; } for (let i = 0; i < 90; i++) o += g(V[i % 14]) + " "; return o; });
t("idx", () => { let a = [1, 2, 3, 4.5, 5], o = ""; function g(c) { a[c | 0] = c; let w = 0; do { a[c | 0] = 31 * str.length; } while (++w < 4); return a.length; } for (let i = 0; i < 50; i++) o += g(i % 7) + " "; return o + a; });
t("fin", () => { let o = ""; function th(x) { if (x > 3) throw new RangeError(x); return x; } function g(b) { let a = 0; try { for (let i = 0; i < 3; i++) { b = th(b + i); } } finally { a = 65535; } return a + b; } for (let i = 0; i < 40; i++) { let r; try { r = g(i % 5); } catch (e) { r = "!" + e.message; } o += r + " "; } return o; });
t("inc", () => { let o = ""; function g(c) { let k = 0; k += c; c++; return k + c; } for (let i = 0; i < 90; i++) o += g(V[i % 14]) + " "; return o; });
t("neg", () => { let o = ""; function g(c) { return -c + +c; } for (let i = 0; i < 90; i++) o += g(V[i % 14]) + " "; return o; });
t("cmp", () => { let o = ""; function g(c, d) { return (c < d ? 1 : 0) + (c == d ? 2 : 0) + (c != d ? 4 : 0) + (c >= d ? 8 : 0) + (c === d ? 16 : 0); } for (let i = 0; i < 200; i++) o += g(V[i % 14], V[(i * 3 + 1) % 14]) + " "; return o; });
t("store", () => { const ta = new Int32Array(4), tf = new Float64Array(4), tu = new Uint8Array(4); let o = ""; function g(c, i) { ta[i] = c; tf[i] = c; tu[i] = c; return ta[i] + tf[i] + tu[i]; } for (let i = 0; i < 90; i++) o += g(V[i % 14], i & 3) + " "; return o; });
t("minmax", () => { let o = ""; function g(c, d) { return Math.max(c, d) + "," + Math.min(c, d); } for (let i = 0; i < 200; i++) o += g(V[i % 14], V[(i * 3 + 1) % 14]) + " "; return o; });
