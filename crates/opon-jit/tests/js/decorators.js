// Decorators: what they get, what they may return, and the order of it all.
// The first part prints what it does when translated by TypeScript 5.9.
const out = [];
const log = (...a) => out.push(a.join(' '));
const attempt = (what, f) => { try { log(what, 'fine', String(f())); } catch (e) { log(what, e.constructor.name); } };
const show = v => typeof v === 'function' ? 'function' : typeof v === 'object' && v ? '{' + Object.keys(v).sort() + '}' : String(v);

// Every kind, public and private, of instances and static: what is passed.
function see(tag) {
  log('evaluate', tag);
  return function (value, c) {
    log('call', tag, c.kind, String(c.name), c.static, c.private, show(value), c.access ? Object.keys(c.access).sort() : '-', typeof c.addInitializer, this === undefined);
    c.addInitializer(function () { log('initializer', tag, typeof this, this === All, !!All && this instanceof All); });
  };
}
const symbol = Symbol('sym');
let All;
{
  @see('class 1') @see('class 2') class A {
    @see('field') a = log('a runs') ?? 1;
    @see('static field') static b = log('b runs') ?? 2;
    @see('method 1') @see('method 2') c() { return 3; }
    @see('static method') static d() { return 4; }
    @see('getter') get e() { return 5; }
    @see('setter') set e(v) { log('set e', v); }
    @see('accessor') accessor f = log('f runs') ?? 6;
    @see('static accessor') static accessor g = log('g runs') ?? 7;
    @see('private field') #h = log('h runs') ?? 8;
    @see('private method') #i() { return 9; }
    @see('private getter') get #j() { return 10; }
    @see('private setter') set #j(v) { log('set j', v); }
    @see('private accessor') accessor #k = 11;
    @see('static private method') static #l() { return 12; }
    @see('static private field') static #m = 13;
    @see('static private accessor') static accessor #n = 14;
    @see('computed') [(log('key'), 'o' + 1)] = 15;
    @see('symbol') [symbol]() { return 16; }
    @see('number') 17() { return 17; }
    @see('string') 'a b' = 18;
    static { log('static block', this === A); }
    plain = log('plain runs');
    constructor() { log('constructor'); }
    sum() { this.#j = 1; return [this.a, this.c(), this.e, this.f, this.#h, this.#i(), this.#j, this.#k, this.o1, this[symbol](), this[17](), this['a b']].join(); }
    static sum() { return [A.b, A.d(), A.g, A.#l(), A.#m, A.#n].join(); }
  }
  All = A;
  log(new A().sum(), A.sum(), A.name, Object.getOwnPropertyNames(A.prototype), Object.getOwnPropertyNames(new A()));
}

// What they return takes the place of what was there.
const twice = (f, c) => function (...a) { return 2 * f.apply(this, a); };
const plus = n => (v, c) => function (x) { log('init', c.name, n, x, typeof this); return x + n; };
const wrap = ({ get, set }, c) => ({
  get() { log('get', String(c.name)); return get.call(this); }, set(v) { log('set', String(c.name), v); set.call(this, v + 1); }, init(v) { return v * 10; },
});
class B {
  @twice @twice m(x) { return x + this.n; }
  n = 1;
  @plus(1) @plus(10) p = 5;
  @plus(2) q;
  @plus(3) static r = 1;
  @twice get s() { return 21; }
  @(f => function (v) { f.call(this, v + 1); }) set s(v) { this.t = v; }
  @wrap @wrap accessor u = 2;
  @wrap static accessor w = 3;
  @twice static x() { return 5; }
  @twice #y() { return 6; }
  @plus(4) #z = 7;
  @wrap accessor #v = 1;
  rest() { this.#v = 5; return [this.#y(), this.#z, this.#v].join(); }
}
const b = new B();
b.s = 3; b.u = 7; B.w = 9;
log(b.m(4), b.p, b.q, B.r, b.s, b.t, b.u, B.w, B.x(), b.rest());
log(JSON.stringify(Object.getOwnPropertyDescriptor(B.prototype, 'm')), Object.keys(b), Object.keys(Object.getOwnPropertyDescriptor(B.prototype, 'u')));

// The class itself.
const extend = (C, c) => class extends C { extra = c.name; };
@extend class D { static self = D; static who() { return D; } a = 1; }
log(D.self === D, D.who() === D, new D().extra, new D().a, Object.getPrototypeOf(D).name);
const E1 = @extend class { }, E2 = @((C, c) => { log('name', String(c.name)); }) class { }, E3 = (@((C, c) => { log('name', String(c.name)); }) class F1 { });
log(E1.name === '', E2.name, E3.name);

// `addInitializer` in the order of calls; `this`; not after the end.
function bound(f, c) { c.addInitializer(function () { this[c.name] = this[c.name].bind(this); }); }
class I { v = 'bound'; @bound get1() { return this.v; } }
{ const { get1 } = new I(); log(get1()); }
let late;
class J { @((f, c) => { late = c.addInitializer; }) m() { } }
attempt('too late', () => late(() => { }));
attempt('no function', () => { class K { @((f, c) => { c.addInitializer(1); }) m() { } } });

// `access` reaches the members, private ones too.
const access = {};
const keep = (v, c) => { access[String(c.name)] = c.access; };
class L { @keep #a = 1; @keep #b() { return 'b'; } @keep c = 3; @keep accessor #d = 4; @keep static #e = 5; static has(o) { return #a in o; } }
{
  const l = new L();
  access['#a'].set(l, 10); access.c.set(l, 30); access['#d'].set(l, 40);
  log(access['#a'].get(l), access['#b'].get(l)(), access.c.get(l), access['#d'].get(l), access['#e'].get(L));
  log(access['#a'].has(l), access['#a'].has({}), access.c.has(l), access.c.has({}), access['#b'].has(l), access['#b'].has(L));
  attempt('foreign', () => access['#a'].get({}));
}

// The `this` of decorators, and forms of them.
const home = { list: [], add(v, c) { this.list.push(c.name); }, make(n) { return (v, c) => { this.list.push(n + c.name); }; }, deep: { add(v, c) { this.seen = c.name; } } };
class M { @home.add a; @home.make('x') b; @home.deep.add c; @(home.make('y')) d; @(true ? home.make('z') : 0) e() { } }
log(home.list, home.deep.seen);

// Errors.
attempt('returns 1', () => { class N { @(() => 1) m() { } } });
attempt('returns {}', () => { class N { @(() => ({})) f; } });
attempt('accessor returns 1', () => { class N { @(() => 1) accessor f; } });
attempt('accessor get 1', () => { class N { @(() => ({ get: 1 })) accessor f; } });
attempt('class returns {}', () => { @(() => ({})) class N { } });
attempt('not a function', () => { class N { @(1) m() { } } });
attempt('throws', () => { class N { @(() => { throw new RangeError(); }) m() { } } });

// Inheritance; fields of a derived class; `super`.
class Q { hello() { return 'Q'; } @plus(1) f = 1; }
class R extends Q { @(f => function () { return f.call(this) + '!'; }) hello() { return super.hello() + 'R'; } @plus(5) f = 2; constructor() { log('before'); super(); log('after', this.f); } }
log(new R().hello(), new R().f);

// Hot code.
function counted(f, c) { let n = 0; return function (...a) { n++; return f.apply(this, a) + n; }; }
class T { @counted add(x) { return x; } @plus2 y = 1; @wrap2 accessor z = 1; }
function plus2() { return x => x + 2; }
function wrap2({ get }) { return { get() { return get.call(this) + 1; } }; }
{
  let sum = 0;
  const t = new T();
  for (let i = 0; i < 3000; i++) { const o = new T(); sum += t.add(1) + o.y + o.z; o.z = i; sum += o.z; }
  log(sum);
  const all = [];
  for (let i = 0; i < 200; i++) { @((C, c) => { c.addInitializer(function () { this.i = i; }); }) class U { @plus2 a = i; } all.push(U.i + new U().a); }
  log(all.reduce((a, b) => a + b));
}

// Metadata, where there is the symbol for it.
Symbol.metadata ??= Symbol('Symbol.metadata');
const mark = (v, c) => { c.metadata[c.name] = c.kind; };
class W { @mark a; @mark b() { } }
@mark class X extends W { @mark c; }
log(JSON.stringify([W[Symbol.metadata], X[Symbol.metadata]]), X[Symbol.metadata].a, Object.getPrototypeOf(X[Symbol.metadata]) === W[Symbol.metadata], Object.getPrototypeOf(W[Symbol.metadata]));
(globalThis.print ?? console.log)(out.splice(0).join('\n'));

// TypeScript cannot translate these, or does it differently.
attempt('binding', () => { @((C) => { G; }) class G { } });
attempt('binding later', () => { @((C, c) => { c.addInitializer(() => log(typeof H)); }) class H { } return typeof H; });
class P { @twice m() { return 1; } m() { return 2; } }
log(new P().m());
function* make() { class S { @(yield 'first') m() { return 1; } @(yield 'second') [yield 'key'] = 1; } return S; }
{
  const g = make(), steps = [g.next().value, g.next((f, c) => { log('got', c.name); }).value, g.next((f, c) => { log('got', String(c.name)); }).value];
  const S = g.next('named').value;
  log(steps, new S().named);
}
(async () => {
  const d = async () => (f, c) => { log('async', c.name); };
  class V { @(await d()) m() { } @(await d()) [await 'key'] = 1; }
  log(Object.keys(new V()));
  (globalThis.print ?? console.log)(out.join('\n'));
})();
