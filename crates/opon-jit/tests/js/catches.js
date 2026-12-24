// `return f()` in strict code is a tail call, but not where a `catch` of the
// same function is waiting.
'use strict';
function boom() { throw 'x'; }
const out = [];
const t = (name, f) => { let r; try { r = f(); } catch (e) { r = 'ESCAPED ' + e; } out.push(name + ': ' + r); };
t('plain', function () { try { return boom(); } catch (e) { return 'caught'; } });
t('cond', function () { try { return true ? boom() : 1; } catch (e) { return 'caught'; } });
t('comma', function () { try { return 0, boom(); } catch (e) { return 'caught'; } });
t('and', function () { try { return 1 && boom(); } catch (e) { return 'caught'; } });
t('or', function () { try { return 0 || boom(); } catch (e) { return 'caught'; } });
t('nullish', function () { try { return null ?? boom(); } catch (e) { return 'caught'; } });
t('method', function () { const o = { boom }; try { return o.boom(); } catch (e) { return 'caught'; } });
t('spread', function () { try { return boom(...[1]); } catch (e) { return 'caught'; } });
t('tagged', function () { try { return boom``; } catch (e) { return 'caught'; } });
t('if', function () { try { if (true) return boom(); } catch (e) { return 'caught'; } });
t('block', function () { try { { return boom(); } } catch (e) { return 'caught'; } });
t('loop', function () { try { for (;;) return boom(); } catch (e) { return 'caught'; } });
t('for-of', function () { let c = 0; const it = { [Symbol.iterator]() { return { next() { return { value: 1, done: false } }, return() { c++; return {} } } } }; try { for (const x of it) return boom(); } catch (e) { return 'caught ' + c; } });
t('switch', function () { try { switch (1) { case 1: return boom(); } } catch (e) { return 'caught'; } });
t('label', function () { try { a: { return boom(); } } catch (e) { return 'caught'; } });
t('nested', function () { try { try { return boom(); } finally { out.push('fin'); } } catch (e) { return 'caught'; } });
t('finally', function () { try { return boom(); } finally { return 'finally'; } });
t('in catch', function () { try { try { throw 1 } catch (e) { return boom(); } } catch (e) { return 'caught'; } });
t('catch+finally', function () { let f = 0; try { try { throw 1 } catch (e) { return boom(); } finally { f = 1 } } catch (e) { return 'caught ' + f; } });
t('in finally', function () { try { try { } finally { return boom(); } } catch (e) { return 'caught'; } });
t('arrow', function () { try { return (() => boom())(); } catch (e) { return 'caught'; } });
t('async', function () { let r = 'pending'; (async () => { try { return boom(); } catch (e) { r = 'caught'; } })(); return r; });
t('gen', function () { return [...(function* () { try { return yield* [boom()]; } catch (e) { yield 'caught'; } })()][0]; });
t('eval', function () { return eval('"use strict"; (function () { try { return boom(); } catch (e) { return "caught"; } })()'); });
t('using', function () { let d = 0; const f = function () { using x = { [Symbol.dispose]() { d++; } }; return (() => d)(); }; return f() + ',' + d; });
t('using call', function () { let d = 0; const g = () => d; const f = function () { using x = { [Symbol.dispose]() { d++; } }; return g(); }; return f() + ',' + d; });
print(out.join('\n'));
if (out.some((line) => line.includes('ESCAPED'))) throw new Error('a catch was left out');
