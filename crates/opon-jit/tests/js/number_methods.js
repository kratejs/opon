// Methods of numbers, strings and booleans that come, go and change on their way to Object.prototype, after the code that calls them was made. Each starts with functions of its own.
const say = typeof print === 'function' ? print : console.log, O = Object.prototype, N = Number.prototype;
const make = body => { const f = Function('n', body); return k => { let a; for (let i = 0; i < k; i++) a = f(i); return a; }; };
const calls = { int: name => `return (n | 0).${name}(null);`, double: name => `return (n + 0.5).${name}(null);`, string: name => `return ('s' + n).${name}(null);`, bool: name => `return (n > 5).${name}(null);` };
const protos = { int: N, double: N, string: String.prototype, bool: Boolean.prototype }, define = (o, k, value) => Object.defineProperty(o, k, { value, writable: true, configurable: true });
const steps = [
  ['shadowed', 'isPrototypeOf', p => define(p, 'isPrototypeOf', function () { return 'shadow ' + typeof this; }), p => { p.isPrototypeOf = () => 'other'; }, p => delete p.isPrototypeOf],
  ['getter', 'propertyIsEnumerable', p => Object.defineProperty(p, 'propertyIsEnumerable', { get() { return () => 'got ' + typeof this; }, configurable: true }), p => delete p.propertyIsEnumerable],
  ['own', 'mine', p => define(p, 'mine', () => 'first'), p => define(p, 'mine', () => 'second'), p => { for (let i = 0; i < 80; i++) define(p, 'more' + i, i); }, p => define(p, 'mine', () => 'third'), p => { for (let i = 0; i < 80; i++) delete p['more' + i]; }, p => define(O, 'mine', () => 'of all'), p => delete p.mine, p => delete O.mine],
  ['between', 'hasOwnProperty', p => Object.setPrototypeOf(p, { __proto__: O, hasOwnProperty() { return 'between'; } }), p => Object.setPrototypeOf(p, O)],
];
for (const kind in calls) for (const [what, name, ...changes] of steps) {
  if (what === 'own') define(protos[kind], 'mine', () => 'zero');
  const run = make(calls[kind](name)), ask = () => { try { return String(run(300)); } catch (e) { return e.name; } }; for (let i = 0; i < 40; i++) run(300);
  const r = [ask()]; for (const change of changes) { change(protos[kind]); r.push(ask()); } say(kind, what, r.join(', '));
}
const f = make('return (n | 0).toString() + (n | 0).toFixed(1) + (n | 0).valueOf();'); for (let i = 0; i < 40; i++) f(300); const r = [f(9)]; const old = N.toFixed; N.toFixed = () => 'F'; r.push(f(9)); N.toFixed = old; r.push(f(9)); delete N.toFixed; try { f(9); } catch (e) { r.push(e.name); } define(N, 'toFixed', old); r.push(f(9)); say('usual', r.join(', '));
