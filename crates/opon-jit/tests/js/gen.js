function* g(a) { try { const x = yield a; print("got", x); yield* inner(); return 5; } finally { print("cleanup"); } }
function* inner() { yield 10; yield 20; }
let it = []; for (const v of g(1)) { it[it.length] = v; } print(it[0], it[1], it[2]);
for (const v of g(7)) { print(v); break; }
function* fibs() { let [a, b] = [0, 1]; for (;;) { yield a; [a, b] = [b, a + b]; } }
let n = 0; for (const f of fibs()) { if (n++ > 10) break; print(f); }
