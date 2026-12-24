// `Symbol.hasInstance` that cannot be written but defined again: neither a shape nor a prototype changes with its value.
const say = typeof print === 'function' ? print : console.log;
const usual = Function.prototype[Symbol.hasInstance], define = (c, value, more) => Object.defineProperty(c, Symbol.hasInstance, { value, writable: false, configurable: true, ...more });
const asks = c => { const f = Function('x', 'c', 'return x instanceof c'); let n = 0; for (let i = 0; i < 3000; i++) n += f(i & 1 ? {} : new c, c); return [f, () => { let n = 0; for (let i = 0; i < 3000; i++) n += f({}, c); return n; }, n]; };
{ class B {} define(B, usual); class A extends B {} const [, again, n] = asks(A); const r = [n, again()]; define(B, () => true); r.push(again()); define(B, usual); r.push(again()); define(B, () => false); r.push(again()); delete B[Symbol.hasInstance]; r.push(again()); say('inherited', r.join()); }
{ class A {} define(A, usual); const [, again, n] = asks(A); const r = [n, again()]; define(A, () => true); r.push(again()); say('own', r.join()); }
{ class A {} define(A, usual, { configurable: false }); const [, again, n] = asks(A); say('fixed', n, again()); }
{ class A {} const [, again, n] = asks(A); const r = [n, again()]; define(A, () => true); r.push(again()); say('none before', r.join()); }
{ class A {} define(A, usual, { writable: true }); const [, again, n] = asks(A); const r = [n, again()]; A[Symbol.hasInstance] = () => true; r.push(again()); say('writable', r.join()); }
{ const A = function () {}; const [f, again, n] = asks(A); const r = [n, again()], x = new A; A.prototype = { other: 1 }; r.push(f(x, A), f(new A, A), again()); say('prototype', r.join()); }
