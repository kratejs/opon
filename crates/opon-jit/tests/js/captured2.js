// As captured.js, but what the code leaves with was itself replaced by
// something else after the state was written down. `f26` gives nothing back, and
// `w27` and `v34` do not exist: that is part of what it takes.
let done = 0;
function fmt(v, d) {};
function mk(n) { let c = n; return { inc() {}, set(v) { c = v; } }; };
function reset() {; clo = mk(3); }
function f26(a, b, c) { L28: do { clo.set((typeof a).length); b = a; } while (++w27 < 1); const h35 = p36 => b; if (c === b) { if (a & 1) { switch (v34) { case 1: { const h53 = p54 => a; } } } } }
{ reset(); const pools = [[1, -1, 1, 12345, -65536], [4294967296, 0.5, 9007199254740991, 31, 4294967296, NaN], [-1073741824, 65536, 4294967296, 2147483648, -0x80000000, 1000]]; for (let i = 0; i < 54; i++) { const p = pools[i < 18 ? 0 : i < 36 ? 1 : 2]; try { r = fmt(f26(p[i % p.length], p[1 % p.length], p[1 % p.length])); } catch (e) { done++; } } }
print(done, 'rounds');
