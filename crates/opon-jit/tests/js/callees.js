// What errors about calls name, which every tier must word alike.
const console = { log: print };
const o = {}, u = undefined, f = { g: () => 1 }; class S { x() { super.y(); } }
const t = f => { try { f() } catch (e) { console.log(e.message) } };
t(function () { new u() }); t(function () { new o.len() }); t(function () { new f.g() }); t(function () { new f.g }); t(function () { new (o.a.b) }); t(function () { new Math.max(1) });
t(function () { return new Symbol() }); 
t(function () { new S().x() }); t(function () { o?.len() }); t(function () { this.zz() }.bind(o)); t(function () { let q = [1]; q[0].x() }); t(function () { let q = () => 1; q().x() });t(function () { o.len`a` }); t(function () { o.len(...[1]) }); t(function () { new o.len(...[1]) });
t(function () { return o.len(); }); t(function () { 'use strict'; return o.len(); }); t(function () { o.len(); });
t(function () { 'use strict'; o.len(); }); t(function () { 'use strict'; return u(); }); t(function () { return u(); });
t(function () { 'use strict'; return f.r(1); }); t(function () { 'use strict'; return o["a" + 1](1); }); t(() => { 'use strict'; return new o.len(); });
function hot() { "use strict"; for (let i = 0; i < 1; i++) {} return o.len(); }
for (let i = 0; i < 50; i++) if (i % 10 === 9) t(hot); else try { hot(); } catch {}
