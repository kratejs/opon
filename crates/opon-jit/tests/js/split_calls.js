// Method calls on objects of several shapes, in loops, where what is built in place turns out to call something: the loop is built again then.
const say = typeof print === 'function' ? print : console.log;
let calls = 0; const far = (a, b) => { calls++; let s = 0; for (const x of [a, b, a]) s += x; try { if (s === -1) throw s; } catch (e) { s = 0; } return s; };
function big(n) { let r = n; for (let i = 0; i < 3; i++) { r = (r * 31 + i) | 0; r ^= r >>> 3; r = (r + n) | 0; r = Math.imul(r, 7); r ^= r << 2; r = (r + 11) | 0; r = r % 1000003; r = (r - i) | 0; r = (r ^ 5) | 0; r = (r & 0xffffff) | 0; r = (r + 1) | 0; r = (r * 3) | 0; r = r ^ 9; r = (r + n) | 0; } return r; }
class A { constructor(v) { this.v = v; } get(k) { return this.v + k; } sum(k) { return far(this.v, k); } }
class B { constructor(v) { this.w = 1; this.v = v; } get(k) { const t = big(k); return this.v - t; } sum(k) { return this.v + k; } }
class C { constructor(v) { this.x = 1; this.y = 2; this.v = v; } get(k) { let s = 0; for (let i = 0; i < 3; i++) s += far(i, k); return s; } sum(k) { return big(k) + this.v; } }
class D extends B { constructor(v) { super(v); this.z = 0; } get(k) { return super.get(k) + this.z++; } }
const make = [v => new A(v), v => new B(v), v => new C(v), v => new D(v)];
for (let n = 1; n <= 4; n++) {
  const all = []; for (let i = 0; i < 24; i++) all.push(make[(i * 5) % n](i));
  const one = (l, k) => { let s = 0; for (let i = 0; i < l.length; i++) s = (s + l[i].get(k + i)) | 0; return s; };
  const two = (l, k) => { let s = 0; for (const o of l) for (let j = 0; j < 3; j++) { s = (s + o.sum(k + j)) | 0; s = (s ^ l[j].get(s & 7)) | 0; } return s; };
  const three = (l, k) => { let s = 0, o = l[0]; do { let j = 0; while (j < 2) { s = (s * 3 + o.get(j) + o.sum(k)) | 0; j++; } o = l[(s >>> 1) % l.length]; } while (k-- > 0); return s; };
  let h = 0; for (let r = 0; r < 150; r++) h = (h * 7 + one(all, r) + two(all, r) + three(all, r % 9)) | 0;
  say(n, h, calls);
}
// The first call of the round is in a short function that is built in place late in a long one, and more shapes follow.
const apart = function (a) { return arguments.length + a; }; // Never built in place.
class S { constructor(v) { this.v = v; } get(k) { return apart(k); } } class T { constructor(v) { this.t = 1; this.v = v; } get(k) { return apart(k + this.v); } } class U { constructor(v) { this.a = 1; this.b = 2; this.v = v; } get(k) { return this.v ^ k; } }
const late = (l, n) => { let s = 0; for (let i = 0; i < n; i++) { for (let j = 0; j < 4; j++) { s = (s + j * i) | 0; s ^= i; s = (s * 5 + 1) | 0; s = (s - j) | 0; s ^= s >>> 7; } s = (s + 3) | 0; s = (s ^ 12) | 0; s = (s * 9) | 0; const o = l[i % l.length]; s = (s + o.get(s & 63)) | 0; s ^= 1; } return s; };
for (const l of [[new S(1), new T(2)], [new T(1), new S(2)], [new U(3), new S(1), new T(4)], [new S(5), new U(1)]]) { let h = 0; for (let r = 0; r < 300; r++) h = (h * 3 + late(l, r % 20)) | 0; say(l.length, h); }
