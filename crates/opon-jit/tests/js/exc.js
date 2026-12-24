function t(n) { try { try { if (n == 1) throw 1; if (n == 2) return "r2"; if (n == 3) null.f(); } catch (e) { if (e == 1) throw 2; return "caught"; } finally { print("f1", n); if (n == 4) return "override"; } } catch (e) { return "outer" + e; } finally { print("f2"); } return "end"; }
for (let i = 0; i < 5; i++) print(t(i));
function loop() { for (let i = 0; i < 3; i++) { try { if (i == 1) continue; if (i == 2) break; print("body", i); } finally { print("fin", i); } } return "done"; } print(loop());
function nested() { a: try { try { break a; } finally { print("x"); } } finally { print("y"); } return "z"; } print(nested());
try { (function r() { r(); })(); } catch (e) { print(e.message); }
function thrower() { throw { code: 7 }; } try { thrower(); } catch ({ code }) { print(code); }
print((() => { try { return "a"; } finally { print("b"); } })());
