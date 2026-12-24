// Array methods make plain arrays only for as long as `constructor` and `Symbol.species` are what they were, looked at every time.
const say = typeof print === 'function' ? print : console.log;
class Mine extends Array {} class Other { constructor(n) { this.made = n; } }
const make = a => [a.slice(0, 2), a.map(x => x), a.filter(() => true), a.concat([1]), a.splice(0, 1), a.flat(), a.flatMap(x => x)].map(r => r.constructor === Array ? 'A' : r instanceof Mine ? 'M' : r instanceof Other ? 'O' : '?').join('');
const hot = f => { let r = ''; for (let i = 0; i < 400; i++) r = f([1, 2, 3]); return r; };
const step = (name, change, back) => { const before = hot(make); change(); let now; try { now = make([1, 2, 3]) + hot(make); } catch (e) { now = e.constructor.name; } back(); say(name, before, now, make([1, 2, 3]), hot(make)); };
const proto = Array.prototype, species = Object.getOwnPropertyDescriptor(Array, Symbol.species);
step('constructor', () => { proto.constructor = Mine; }, () => { proto.constructor = Array; });
step('same shape', () => { proto.constructor = { [Symbol.species]: Other }; }, () => { proto.constructor = Array; });
step('getter', () => { Object.defineProperty(proto, 'constructor', { get: () => Mine, configurable: true }); }, () => { Object.defineProperty(proto, 'constructor', { value: Array, writable: true, enumerable: false, configurable: true }); });
step('deleted', () => { delete proto.constructor; }, () => { Object.defineProperty(proto, 'constructor', { value: Array, writable: true, enumerable: false, configurable: true }); });
step('species', () => { Object.defineProperty(Array, Symbol.species, { get: () => Mine, configurable: true }); }, () => { Object.defineProperty(Array, Symbol.species, species); });
step('species value', () => { Object.defineProperty(Array, Symbol.species, { value: Other, configurable: true }); }, () => { delete Array[Symbol.species]; Object.defineProperty(Array, Symbol.species, species); });
step('species undefined', () => { Object.defineProperty(Array, Symbol.species, { value: undefined, configurable: true }); }, () => { delete Array[Symbol.species]; Object.defineProperty(Array, Symbol.species, species); });
{ const a = [1, 2, 3]; let r = hot(make); a.constructor = Mine; r += make(a); const b = Object.setPrototypeOf([1, 2, 3], Mine.prototype); say('one', r, make(b), make(new Mine(1, 2, 3)), hot(make)); }
for (let k = 0; k < 40; k++) { proto['extra' + k] = k; Array['other' + k] = k; if (hot(make) !== 'AAAAAAA') say('lost', k); } for (let k = 0; k < 40; k += 2) { delete proto['extra' + k]; delete Array['other' + k]; if (hot(make) !== 'AAAAAAA') say('lost', k); } for (let k = 1; k < 40; k += 2) delete proto['extra' + k];
let churn = 0; for (let k = 0; k < 3000; k++) { const o = { ['c' + k % 300]: k }; churn += Object.keys(o).length + make([1, 2]).length; } say('churn', churn, hot(make));
