// `for`-`in` over objects whose prototypes, or they themselves, lost a property: its entry in the shape stays, without a key.
const say = typeof print === 'function' ? print : console.log, names = o => { let r = ''; for (const k in o) r += k + ','; return r; };
const lost = () => { const o = { a: 1, b: 2, c: 3 }; delete o.a; return o; };
say(names(lost()), names(Object.create(lost())), names(Object.create(Object.create(lost()))));
const make = [() => [1, 2], () => new Uint8Array(2), () => Object('ab'), () => ({ 0: 1, z: 1 }), () => new Proxy({ 1: 1 }, {}), () => (function () { return arguments; })(1), () => Object.assign(() => 1, { f: 1 })];
for (let round = 0; round < 3; round++) for (const m of make) for (const left of [{}, { stays: 1 }]) { const P = { gone: 1, ...left, gone2: 2 }, o = m(); Object.setPrototypeOf(o, Object.create(P)); delete P.gone; const first = names(o); delete P.gone2; say(first, names(o)); }
// The legacy `f.arguments` of a function that never mentions it: machine code keeps none of its values, so nothing but the function's own may show.
const key = ['argu', 'ments'].join(''), seen = new Set, inner = f => { const a = f[key]; for (const x of [a[0], a[1]]) if (x !== undefined && typeof x !== 'number') seen.add(typeof x); return typeof a; };
function two(a, b) { a = a + 1; return inner(two); } for (let i = 0; i < 3000; i++) { two(i, 5); [7, 8].map(two); two.call(null, 1, 2, 3); } say('strange values: ' + [...seen].join(), two[key]);
