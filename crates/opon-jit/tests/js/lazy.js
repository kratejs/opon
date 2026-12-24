// Built-in objects are made when something first touches them. Here that is code
// which has been compiled already, or whose caches have learned that a property
// is missing.
const make = (0, eval);

// A miss that a cache holds, and then the property.
const later = [
  ["'a'", () => String], ["1", () => Number], ["1.5", () => Number], ["true", () => Boolean],
  ["Symbol.iterator", () => Symbol], ["1n", () => BigInt], ["[]", () => Array], ["({})", () => Object],
  ["(() => {})", () => Function], ["[].values()", () => Iterator], ["''.matchAll(/a/g)", () => Iterator],
  ["new Set().keys()", () => Iterator], ["(function* () {})()", () => Iterator],
  ["/a/", () => RegExp], ["new Uint8Array(1)", () => Uint8Array], ["new RangeError()", () => Error],
];
for (const [text, owner] of later) {
  const count = make(`(function (v) { let n = 0; for (let i = 0; i < 300; i++) if (v.added !== undefined) n += v.added; return n; })`);
  const value = make(text);
  const before = count(value) + count(value);
  owner().prototype.added = 1;
  const after = count(value) + count(make(text));
  delete owner().prototype.added;
  print(text, before, after, count(value));
}

// The first use in the middle of a hot loop, and then many more.
const uses = [
  "new Map([[1, 2]]).size", "new Set('aab').size", "[...new Map([[1, 2]])][0][1]", "Math.max(i, 3)",
  "JSON.stringify([i & 1]).length", "JSON.parse('[1, 2]').length", "new Date(5).getTime()", "/a(b)/.exec('ab')[1].length",
  "'a-b'.split('-').length", "'abc'.replace(/b/, 'xy').length", "[...'ab'].length", "`${i & 1}`.length",
  "(i & 1).toFixed(2).length", "Number('12') + parseInt('7')", "Number.parseInt === parseInt", "true.toString().length",
  "Symbol('ab').description.length", "Object(1n) == 1n", "BigInt(i & 1).toString().length", "new Float64Array(3).length",
  "new Uint8Array([1, 2]).subarray(1)[0]", "new Uint16Array(new Set([1, 2])).length", "new DataView(new ArrayBuffer(8)).byteLength",
  "new WeakMap([[{}, 1]]) instanceof WeakMap", "new WeakRef({}) instanceof WeakRef", "Reflect.ownKeys({ a: 1 }).length",
  "new Proxy({ a: 2 }, {}).a", "Object.keys({ a: 1, b: 2 }).length", "Array.from({ length: 2 }).length",
  "[3, 1, 2].sort((a, b) => a - b)[0]", "[1, 2].map((x) => x * 2)[1]", "[1, 2].entries().next().value.length",
  "(() => { try { null.x } catch (e) { return e.name.length } })()", "(() => { try { missing } catch (e) { return e.message.length } })()",
  "(() => { try { [].length = -1 } catch (e) { return e instanceof RangeError } })()", "new Error('ab').message.length",
  "[...(function* () { yield 4; })()][0]", "[1, 2].values().map((x) => x + 1).next().value", "Iterator.from([5]).next().value",
  "(async () => {})() instanceof Promise", "(async function* () {})()[Symbol.asyncIterator]().constructor === undefined",
  "Atomics.add(new Int32Array(1), 0, 1)", "new (class extends Map {})().size", "new (class extends Error {})('abc').message.length",
  "typeof Temporal.Now", "typeof ShadowRealm", "new DisposableStack().disposed", "globalThis['Int8' + 'Array'].BYTES_PER_ELEMENT",
];
for (const text of uses) {
  const f = make(`(function (n) { let s = 0; for (let i = 0; i < n; i++) if (i >= 250) { const v = ${text}; s += typeof v === 'string' ? v.length : Number(v); } return s; })`);
  print(text, f(500), f(500));
}
print(Object.getOwnPropertyNames(globalThis).filter((n) => typeof globalThis[n] === "function").length > 50);
