// Generators resumed by for-of and next() from every tier, ended in every way.
function t(name, f) { let r; try { r = f(); } catch (e) { r = "threw " + e; } print(name + ": " + r); }
function* count(n) { for (let i = 0; i < n; i++) { const x = yield i; if (x) n += x; } return "end"; }
t("deep", () => { function* d(n) { if (n) for (const x of d(n - 1)) yield x + 1; else yield 0; } let s = 0; for (const x of d(500)) s += x; return s; });
t("toodeep", () => { function* d() { for (const x of d()) yield x; } try { for (const x of d()) return x; } catch (e) { return e.constructor.name; } });
