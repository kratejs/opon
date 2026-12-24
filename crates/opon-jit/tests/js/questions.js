// typeof, instanceof, in and hasOwn: answered from the shapes seen before, and asked again when shapes, prototypes, constructors or keys change.
const say = typeof print === 'function' ? print : console.log;
class A { constructor() { this.a = 1; } } class B extends A { constructor() { super(); this.b = 2; } } class C { constructor() { this.c = 3; } }
function Old() { this.o = 1; } const own = Object.prototype.hasOwnProperty;
const isA = o => o instanceof A, isOld = o => o instanceof Old, hasB = o => 'b' in o, ownB = o => Object.hasOwn(o, 'b'), ownB2 = o => o.hasOwnProperty('b'), inKey = (k, o) => k in o, is = (o, F) => o instanceof F;
const names = v => (typeof v === 'object' ? 'o' : '') + (typeof v === 'function' ? 'f' : '') + (typeof v === 'undefined' ? 'u' : '') + (typeof v !== 'object' ? 'n' : '') + (typeof v == 'string' ? 's' : '') + (typeof v === 'number' ? '#' : '') + (typeof v === 'boolean' ? 'b' : '') + (typeof v === 'symbol' ? 'y' : '') + (typeof v === 'bigint' ? 'i' : '') + typeof v;
const run = (f, list, n = 400) => { let r = ''; for (let i = 0; i < n; i++) { r = ''; for (const v of list) r += f(v) + ' '; } return r; };
const values = [1, 1.5, -0, NaN, 'text', '', true, null, undefined, {}, [], x => x, class {}, Math.max, Symbol('s'), 5n, new Map, /x/, new Proxy({}, {}), new Proxy(() => 1, {}), function () { return arguments; }(1), new Date(0)];
say('typeof', run(names, values));
{ const t = [1, 'a', {}, null, undefined, x => x]; let s = 0; for (let i = 0; i < 9000; i++) { const v = t[i % 6]; s += typeof v === 'object' ? 1 : typeof v === 'function' ? 2 : 3; } say('mixed', s); }

// One shape, a few, too many; then values that are no objects.
const a = new A, b = new B, c = new C, plain = {}, bare = Object.create(null), old = new Old;
for (const list of [[a], [a, b], [a, b, c, plain], [a, b, c, plain, bare, old, [], new Map, () => 1]]) for (const f of [isA, isOld, hasB, ownB]) say(list.length, run(f, list));
say('primitives', run(isA, [a, 1, 'x', null, undefined, true, 5n]), run(x => { try { return hasB(x); } catch (e) { return e.constructor.name; } }, [b, 1, null, 'x', b]));
say('method', run(ownB2, [a, b, c, plain]), run(o => own.call(o, 'a'), [a, b, c, bare, [], 'a', 1]));

// The answer changes while everything is hot.
const log = [];
const ask = () => log.push(run(isA, [a, b, c], 60) + run(hasB, [a, b, c], 60) + run(ownB, [a, b, c], 60));
ask(); A.prototype.b = 1; ask(); delete A.prototype.b; ask();
Object.setPrototypeOf(C.prototype, A.prototype); ask(); Object.setPrototypeOf(C.prototype, Object.prototype); ask();
Object.setPrototypeOf(c, B.prototype); ask(); Object.setPrototypeOf(c, C.prototype); ask();
delete b.b; ask(); b.b = 1; ask(); c.b = undefined; ask(); Object.prototype.b = 1; ask(); delete Object.prototype.b; ask();
say(log.join('|'));
// A constructor gets another prototype; one that says itself what its instances are; one that is no function.
const before = run(isOld, [old, new Old, {}]); Old.prototype = { other: 1 }; const between = run(isOld, [old, new Old, {}]); Old.prototype = Object.getPrototypeOf(old); say('prototype', before, between, run(isOld, [old, new Old, {}]));
class Even { static [Symbol.hasInstance](n) { return n % 2 === 0; } } say('own', run(x => x instanceof Even, [1, 2, 3, 4]));
const odd = []; for (let i = 0; i < 600; i++) { const F = i < 400 ? A : i % 5 === 0 ? B : i % 5 === 1 ? Old : i % 5 === 2 ? A.bind(null) : i % 5 === 3 ? Even : Array; const r = is(i % 2 ? a : b, F); if (i > 395 && i < 406) odd.push(r); } say('others', odd.join());
{ let caught = 0; for (let i = 0; i < 500; i++) try { is(a, i < 450 ? A : i % 2 ? {} : () => 1); } catch (e) { if (e instanceof TypeError) caught++; } say('errors', caught); }
Object.defineProperty(A, Symbol.hasInstance, { value: () => 'yes', configurable: true }); const patched = run(isA, [a, c]); delete A[Symbol.hasInstance]; say('patched', patched, run(isA, [a, c]));

// Proxies answer themselves, also as prototypes.
let traps = 0; const P = new Proxy({}, { has: (t, k) => { traps++; return k === 'b'; }, getPrototypeOf: () => { traps++; return A.prototype; }, getOwnPropertyDescriptor: () => { traps++; } });
const child = Object.create(P); run(hasB, [a, b]); run(isA, [a, b]); run(ownB, [a, b]); say('proxies', run(hasB, [P, child, b], 50), run(isA, [P, child, b], 50), run(ownB, [P, child, b], 50), traps);

// Names that change, are symbols, indexes, made of parts, or `length`.
const S = Symbol('k'), keyed = { x: 1, [S]: 2, 5: 3, k1: 4 }, keys = ['x', 'y', S, 5, '5', 'k' + 1, 'toString', 'length']; let bits = ''; for (let r = 0; r < 300; r++) { bits = ''; for (const k of keys) bits += +inKey(k, keyed) + '' + +inKey(k, [1]) + +Object.hasOwn(keyed, k); } say('keys', bits);
const len = o => 'length' in o, ownLen = o => Object.hasOwn(o, 'length'); say('length', run(len, [plain, bare]), run(len, [plain, [], x => x, bare, Object.setPrototypeOf([], null)]), run(ownLen, [plain, [], x => x, Object('abc'), new Uint8Array(3)]));
const makes = i => { const o = { a: 1 }; if (i & 1) o.b = 2; return 'b' in o; }; let made = 0; for (let i = 0; i < 5000; i++) made += makes(i); say('made', made);
const dict = {}; let hits = 0; for (let i = 0; i < 3000; i++) { const k = 'w' + i % 97; if (!Object.hasOwn(dict, k)) dict[k] = 0; else hits++; if (i % 50 === 0) delete dict['w' + i % 13]; } say('dictionary', hits, Object.keys(dict).length);
