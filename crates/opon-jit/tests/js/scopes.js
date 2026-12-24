var fs = [], k = 0;
for (let i = 0, j = 10; i < 3; i++, j--) { fs[k++] = () => i * 100 + j; } print(fs[0](), fs[1](), fs[2]());
for (const x of [1, 2]) { fs[k++] = () => x; } print(fs[3](), fs[4]());
{ function hoisted() { return "h"; } } print(hoisted());
function outer() { var r = inner(); function inner() { return v; } var v = 3; return r + "" + inner(); } print(outer());
(function () { var x = 1; { let x = 2; print(x); } print(x); try { throw 5; } catch (x) { var x = 9; print(x); } print(x); })();
function dflt(a, b = () => a, c = b()) { a = 9; return b() + "," + c; } print(dflt(1));
function shadow(x) { var x; return x; } print(shadow(4));
print((function f() { f = 1; return typeof f; })());
print(typeof hidden, (function () { return typeof this; }).call === undefined);
switch (1) { case 0: let q = 1; default: print(typeof (() => 1)); }
