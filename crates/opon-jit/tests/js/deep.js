function d(n) { return n === 0 ? 0 : 1 + d(n - 1); }
let ok = 0; for (let i = 0; i < 300; i++) ok += d(i * 30); print(ok);
let over = 0; function inf(n) { over = n; return inf(n + 1) + 1; }
for (let i = 0; i < 3; i++) try { inf(0); } catch (e) { print(e instanceof RangeError, over > 5000); }
function thrower(n) { if (n === 0) throw new Error("x"); return thrower(n - 1) + 1; }
let caught = 0; for (let i = 0; i < 20000; i++) try { thrower(i % 9); } catch (e) { caught++; } print(caught);
function* g(n) { for (let i = 0; i < n; i++) yield d(i); } let s = 0; for (let k = 0; k < 500; k++) for (const v of g(20)) s += v; print(s);
print([3, 1, 2].map(x => d(x * 1000)).join());
function C(a) { this.a = a; if (a > 5) return { a: -1 }; if (a > 3) return 7; } let t = 0; for (let i = 0; i < 5000; i++) t += new C(i % 8).a; print(t);
{ // Constructors that are built in, up to the end of the stack.
  const depth = () => { try { return depth(new Map([[1, 1]])) + 1; } catch (e) { return e instanceof RangeError ? 0 : NaN; } }; (typeof print === 'function' ? print : console.log)(depth() > 100);
}
