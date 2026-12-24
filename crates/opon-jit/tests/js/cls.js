class P { constructor() { this.n = new.target === P; } get x() { return this._x ?? "none"; } set x(v) { this._x = v; } static #c = 0; static inc() { return ++P.#c; } ["m" + 1]() { return 1; } }
class Q extends P { constructor() { const f = () => super(); f(); this.k = () => super.x; } get x() { return "Q" + super.x; } set x(v) { super.x = v * 2; } }
let q = new Q(); print(q.n, q.x, q.k()); q.x = 4; print(q.x, q.k()); P.inc(); print(P.inc());
class R extends Q { y = super.x; z = (() => this.y + "!")(); } let r = new R(); print(r.y, r.z);
class S extends P { constructor(b) { if (b) super(); } } try { new S(false); } catch (e) { print(e.message); } print(new S(true).n);
var o = { __proto__: { hi() { return "proto"; } }, hi() { return "own>" + super.hi(); } }; print(o.hi());
let C = class Named { static who() { return Named === C; } }; print(C.who());
try { class T extends undefinedThing {} } catch (e) { print(e.message); }
class U { static a = 1; static b = this.a + 1; static { this.c = this.b * 2; } } print(U.a, U.b, U.c);
