// Constants that are no objects, used where an object or a function is common.
function attempt(f) {
  try {
    return String(f());
  } catch (e) {
    return e.name + ": " + e.message;
  }
}
class Base {
  1() { return "one"; }
  get 2() { return "two"; }
  true() { return "yes"; }
}
class Derived extends Base {
  one() { return super[1](); }
  two() { return super[2]; }
  yes() { return super[true](); }
  half() { return super[0.5]; }
  none() { return super[null]; }
}
const d = new Derived();
const tests = [
  () => true(), () => 1(), () => 0(), () => 1.5(), () => 0.0(), () => null(), () => "s"(), () => (void 0)(),
  () => { var x = true; return x(); }, () => { var x = 7; return x?.(); }, () => { let x = false; return x`a`; },
  () => new 1(), () => new (true)(), () => (1).x, () => (1).x(), () => true.toString(), () => (5).toFixed(1),
  () => 1 in 2, () => ({}) instanceof 1, () => ({}) instanceof true, () => { for (const x of 1) x; },
  () => { const [a] = 0; return a; }, () => { const [a] = true; return a; }, () => Reflect.apply(1, 2, 3),
  () => { class A extends 1 {} }, () => { class A extends null {} return new A(); }, () => (() => 3).call(0),
  () => typeof 1 === 1, () => typeof true === true, () => { with_ = 1; return with_(); },
  () => d.one(), () => d.two(), () => d.yes(), () => d.half(), () => d.none(),
];
for (const [i, test] of tests.entries()) {
  const seen = new Set();
  for (let n = 0; n < 12; n++) seen.add(attempt(test));
  print(i, ...seen);
}
// Strings among other objects, with properties that strings lack or have.
Object.defineProperty(String.prototype, "getter", { get() { return typeof this; }, configurable: true });
const mixed = ["text", { then: () => "own", at: () => "o", getter: 5 }, "more", [1, 2], { x: 1, then: () => "x", at: () => "x" }, 7];
for (const name of ["then", "at", "getter", "nothing"]) {
  const read = new Function("o", `return o.${name}`);
  const call = new Function("o", `return o.${name}(0)`);
  for (let n = 0; n < 12; n++) {
    const line = mixed.map(o => typeof read(o) + "/" + attempt(() => call(o))).join(" ");
    if (n % 11 === 0) print(name, line);
  }
}
