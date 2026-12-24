// A scope that is never made in memory: one of its variables is copied to the
// other just before the code leaves, which has to make the scope with both.
let r, clo, w27 = 0, v34 = 0, seen = [];
function mk(n) { let c = n; return { inc() {}, set(v) { c = v; } }; };
function reset() {; clo = mk(3); }
function f26(a, b, c) { L28: do { clo.set((typeof a).length); b = a; } while (++w27 < 1); const h35 = p36 => b; if (c === b) { if (a & 1) { switch (v34) { case 1: { const h53 = p54 => a; } } } } return h35; }
{ reset(); const pools = [[1, -1, 1, 12345, -65536], [4294967296, 0.5, 9007199254740991, 31, 4294967296, NaN], [-1073741824, 65536, 4294967296, 2147483648, -0x80000000, 1000]]; for (let i = 0; i < 54; i++) { const p = pools[i < 18 ? 0 : i < 36 ? 1 : 2]; try { r = f26(p[i % p.length], p[1 % p.length], p[1 % p.length]); seen.push(r()); } catch (e) {} } }
print(seen.length, seen.join(" "));
