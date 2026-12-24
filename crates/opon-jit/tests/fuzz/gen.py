"""Random JavaScript programs for comparing the tiers. program(seed) is deterministic; programs terminate."""
import random

EDGE = ["0", "1", "-1", "2", "3", "7", "-7", "31", "32", "33", "255", "1000", "65535", "65536", "0x7fffffff", "-0x80000000",
        "0x40000000", "1073741823", "-1073741824", "4294967295", "4294967296", "9007199254740991", "0.5", "1.5", "-2.5", "-0",
        "NaN", "Infinity", "-Infinity", "1e300", "1e-300", "3.0", "2147483648", "0.1"]
INTS = ["0", "1", "2", "3", "5", "7", "10", "-1", "-3", "100", "12345", "-65536", "8", "16"]
OTHER = ["undefined", "null", "true", "false", "''", "'a'", "'12'", "'xyz'", "'-0'", "[1]", "{valueOf(){return 9}}", "'ab' + 'cd'"]
PRELUDE = """
function fmt(v, d) { switch (typeof v) { case 'number': return Object.is(v, -0) ? '-0' : String(v); case 'string': return JSON.stringify(v.length > 60 ? v.slice(0, 60) + v.length : v);
 case 'undefined': case 'boolean': return String(v); case 'function': return 'fn'; case 'symbol': return 'sym'; }
 if (v === null) return 'null'; if (d > 2) return '..'; if (v instanceof Error) return v.name + ':' + v.message;
 if (Array.isArray(v)) { let s = '['; for (let i = 0; i < Math.min(v.length, 12); i++) s += (i in v ? fmt(v[i], (d || 0) + 1) : '') + ','; return s + v.length + ']'; }
 let s = '{'; for (const k of Object.keys(v).slice(0, 9)) s += k + ':' + fmt(v[k], (d || 0) + 1) + ','; return s + '}'; }
const TXT = 'The quick, brown fox - 12 jumps over 345 lazy dogs; a@b.com = "x\\\\"y" 2024-05-17 é aaab', REX = [/(\\w)\\d/, /\\d+/g, /(a|b)+c?/g, /\\s+|([a-z.@]+)|(\\d+)|[^]/y, /^(\\w+)[^]*?(\\d{2})$/, /(?<=(\\d))\\w/g, /(["'])(?:\\\\.|(?!\\1).)*\\1/, /\\b(?:fox|over|dogs|a)\\b/gi, /(?:)/g, /[^a-z]+/, /(\\d+)-(\\d+)/, /(x)?$/gm, /é|(\\u{e9})/gu, /.*?([aeiou]).*/, /(?!q)[a-q]+/gy, /-?\\d+(?:\\.(\\d+))?(?:e[+-]?\\d+)?/];
class V { constructor(x, y) { this.x = x; this.y = y; } add(o) { return new V(this.x + o.x, this.y + o.y); } len() { return this.x * this.x + this.y * this.y; } get sum() { return this.x + this.y; } set both(v) { this.x = v; this.y = v; } swap() { const t = this.x; this.x = this.y; this.y = t; return this; } }
class W extends V { constructor(x, y, z) { super(x, y); this.z = z; } len() { return super.len() + this.z; } }
function P(a) { this.a = a; this.x = a; if (a === 7) return { x: 'seven', y: 0 }; } P.prototype.y = 4; P.prototype.len = function () { return this.a; };
function id(x) { return x; } function pick(c, a, b) { return c ? a : b; } function addOne(x) { return x + 1; } function thrower(x) { if (x > 3) throw new RangeError('big ' + x); return x; }
function cnt() { return arguments.length; } function rest(a, ...r) { return r.length + a; } function dflt(a, b = a + 1) { return a + b; }
function mk(n) { let c = n; return { inc() { return ++c; }, get() { return c; }, set(v) { c = v; } }; }
function* gen(n) { for (let i = 0; i < n; i++) { const r = yield i * 2; if (r) i += r; } return 'done'; }
function each(xs, f) { let r = 0; xs.forEach((x, i) => { r += +f(x, i) || 0; }); xs.forEach(f); return r; }
function isBig(x) { return x > 2; } const xs1 = x => x * 2, xs2 = (x, i) => { G2 = i; return x; };
let G0 = 1, G1 = 2.5; var G2 = 0; const OBJ = { x: 1, y: 2, n: { x: 3 } };
class F { #p; #q = 1; f = this.#q + 1; constructor(x) { this.#p = x; } get p() { return this.#p; } set p(v) { this.#p = v; } #m(k) { return this.#q + k; } m(k) { this.#q = k; return this.#m(k); } static has(o) { return #p in o; } static peek(o) { return o.#p; } }
class H extends F { h = 2; #own = this.f; own() { return this.#own; } add(k) { return this.#own += k; } }
const Fs = [0, 1, 2].map(n => class { #v = n; bump() { return ++this.#v; } see(o) { return o.#v; } });
const SYM = Symbol('s'), KEYS = ['x', 'y', 'q', 'zz', 'k' + 1, SYM, 'len', '1', 2, 'length'], SH = Array.from({ length: 16 }, (_, i) => { const o = i % 4 === 3 ? Object.create({ q: 'up' }) : {}; for (let k = 0; k < i % 7; k++) o['s' + (i + k) % 9] = k; o.x = i; if (i & 1) o.y = i / 2; o[SYM] = i; return o; }); SH[5] = new V(5, 6); SH[9] = [7, 8, 9]; SH[13] = new F(3);
const fwd = (...r) => dflt(...r), all = (...r) => r.length + (+r[0] || 0), tail2 = (a, ...r) => [a, ...r, ...r].length, both = (f, ...r) => f(...r) + f(...r, 1);
function plus(a, b, c) { return (this === undefined || this === null ? 1 : typeof this === 'object' ? this.x | 0 : 5) + (a | 0) - (b | 0) * 2 + (c | 0); } const minus = (() => { 'use strict'; return function (a, b = 3, ...r) { return (this == null ? 7 : +this.x || 2) - a + b + r.length; }; })(), FN = [plus, minus, (a, b) => (a | 0) + (b | 0), plus.bind({ x: 3 }, 1)], bnd = plus.bind({ x: 9 }, 2), bnd2 = minus.bind(null).bind({ x: 1 }, 4), BN = [bnd, bnd2], own = Object.prototype.hasOwnProperty, via = (f, o, a) => f.call(o, a) + f.apply(o, [a, 1]), keyed = (o, k) => o[k];
const TRIO = [1, 2, 3], LISTS = [[1, 2], [3, 4], [5], [], [1, , 3], [1, 2, 3, 4, 5, 6, 7, 8, 9, 10], [2.5, 'a'], [6, 7]]; class Pm { #k; #twice(x) { return x * 2 + this.#k; } #once(x) { return this.#twice(x) - 1; } f = 4; constructor(k) { this.#k = k; } go(x) { return this.#once(x) + this.f; } } const PM = new Pm(3);
const count = n => { const down = k => k < 1 ? 0 : down(k - 1) + 1, even = k => k === 0 ? 1 : odd(k - 1), odd = k => k === 0 ? 0 : even(k - 1); return down(n) * 2 + even(n); };
function kind(c) { switch (c) { case 'a': return 1; case 'b': return 2; case 'abc': return 3; case 'é': return 4; case 5: return 5; case 'x': case undefined: return 6; } return typeof c === 'string' && c >= 'c' && c <= 'z' ? 7 : 8; }
const LONG = 'abc,xyz é𝒳 the quick brown fox jumps over it, and then some more of the same'.repeat(2), texts = [LONG, LONG.slice(3, 60), LONG.slice(20, 50) + LONG.slice(0, 40), 'plain ascii text, which is long enough to be a slice of', 'plain ascii text, which is long enough to be a slice of'.slice(6, 40), '', 'b'];
"""

class Gen:
    def __init__(self, seed):
        self.r = random.Random(seed); self.funcs = []; self.uid = 0; self.shared = ['id', 'addOne', 'thrower', 'cnt', 'dflt', 'xs1', 'xs2', 'isBig']
        self.depth = 0; self.loop = 0; self.vars = []; self.cost = 1; self.labels = []; self.in_gen = False
    def name(self, p): self.uid += 1; return f"{p}{self.uid}"
    def chance(self, p): return self.r.random() < p
    def pick(self, xs): return self.r.choice(xs)

    # --- expressions; kinds: n number-ish, a anything ---
    def lit(self, k="n"):
        x = self.r.random()
        if k == "a" and x < .18: return self.pick(OTHER)
        return self.pick(INTS) if x < .7 else "(" + self.pick(EDGE) + ")"
    def var(self): return self.pick(self.vars) if self.vars else self.lit()
    def expr(self, d=0, k="n"):
        r = self.r.random()
        if d > 3 or r < .12: return self.lit(k)
        if r < .36: return self.var()
        e = lambda kk=k: self.expr(d + 1, kk)
        c = self.r.randrange(43)
        if c >= 34: return self.newer(e)
        if c >= 30: return self.callback(d) if self.loop < 3 and self.cost < 600 else self.var()
        if c < 6: return f"({e()} {self.pick(['+', '-', '*', '+', '-', '*', '/', '%'])} {e()})"
        if c < 9: return f"({e()} {self.pick(['|', '&', '^', '<<', '>>', '>>>'])} {self.pick([e(), str(self.r.randrange(34)), '0'])})"
        if c == 9: return f"({self.pick(['-', '~', '+', '!'])} {e('n')})"
        if c == 10: return f"({e()} {self.pick(['<', '<=', '>', '>=', '===', '!==', '==', '!='])} {e()} ? {e()} : {e()})"
        if c == 11 and self.chance(.4): return self.regexp(e)
        if c == 11: return f"Math.{self.pick(['floor', 'abs', 'sqrt', 'ceil', 'trunc', 'round', 'sign', 'fround'])}({e('n')})"
        if c == 12: return f"Math.{self.pick(['max', 'min', 'imul', 'pow', 'atan2'])}({e('n')}, {e('n')})"
        if c == 13: return f"({e()} {self.pick(['&&', '||', '??'])} {e()})"
        if c == 14: return f"arr[{self.index()}]"
        if c == 15: return f"{self.obj()}.{self.pick(['x', 'y', 'x', 'y', 'sum', 'z', 'a', 'q'])}"
        if c == 16: return f"{self.obj()}.len()"
        if c == 17: return self.pick(["G0", "G1", "G2", "OBJ.x", "OBJ.n.x", "OBJ.y"])
        if c == 18: return f"id({e()})"
        if c == 19: return f"pick({e()}, {e()}, {e()})"
        if c == 20: return f"addOne({e()})"
        if c == 21: return f"({self.var()} {self.pick(['+=', '-=', '*=', '|=', '^='])} {e()})" if self.vars else e()
        if c == 22: return f"({self.var()}{self.pick(['++', '--'])})" if self.vars else e()
        if c == 23: return self.pick([f"cnt({e()}, {e()})", f"rest({e()}, 1, 2)", f"dflt({e()})", f"dflt({e()}, {e()})"])
        if c == 24: return self.pick([f"ta[{self.index()}]", f"tf[{self.index()}]", f"tu[{self.index()}]", "arr.length", "ta.length", "str.length"])
        if c == 25: return self.pick([f"str.charCodeAt({self.index()})", f"(str[{self.index()}] === 'b' ? 1 : 2)", f"str.charAt({self.index()}).length"])
        if c == 25 and self.chance(.4): return self.pick([f"(mp.has({e()}) ? 1 : 0)", f"mp.get({e()})", f"mp.set({e()}, {e()}).size", f"(st.has({e()}) ? 2 : 3)", f"st.add({e()}).size"])
        if c == 26 and self.chance(.3): return f"`{self.pick(['', 'a', 'x='])}${{{self.var()}}}{self.pick(['', '-', 'é'])}${{{e()}}}`.length"
        if c == 26: return self.pick(["clo.inc()", "clo.get()", f"typeof {e()} === 'number'", f"(typeof {self.var()}).length"])
        if c == 27 and self.funcs and self.cost < 300:
            f, cost = self.pick(self.funcs)
            if cost * max(1, 4 ** self.loop) + self.cost < 3000:
                self.cost += cost * max(1, 4 ** self.loop)
                return f"{f}({e()}, {e()}, {e()})"
        if c == 28: return f"new V({e()}, {e()}).{self.pick(['x', 'len()', 'sum', 'swap().x', 'add(ob).y'])}"
        if c == 29: return f"thrower({e()})"
        return self.var()
    # Constants of all lengths before, between and after ints and short texts.
    def template(self, e, text):
        fixed = lambda: self.pick([""] * 24 + ["€", "é", "𝒳"]) + "abcdefghijklmnopqrstuvwxyz"[:self.pick([0, 0, 1, 1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12])]
        part = lambda: "${" + self.pick([f"{e()} | 0", f"{self.var()} & 1023", f"{text()}.slice(0, {self.var()} & 15)", f"{text()}.slice(2, {self.r.randrange(2, 14)})", "str", "G0"]) + "}"
        return "`" + fixed() + "".join(part() + fixed() for _ in range(self.pick([1, 1, 2, 2, 3]))) + "`"
    # What has places of its own in the table of shapes, names and characters.
    def newer(self, e):
        i, a = self.index, lambda: self.pick([self.lit("a"), self.var(), self.var(), "ob", "str", "arr", f"str[{self.index()}]", "''", "SYM", "3n", "0n"])
        text = lambda: self.pick(["str", f"texts[{i()} % 7 | 0]", "texts[1]", "texts[2]", "texts[4]"])
        shape = lambda: f"SH[{self.var()} & 15]"
        args = lambda n: ', '.join(e() for _ in range(n)); given = lambda: self.pick(["ob", "ob", "ob2", "null", "undefined", "3", shape()])
        listed = lambda: self.pick([f"[{args(2)}]", f"[{args(self.r.randrange(4))}]", "TRIO", "TRIO", f"LISTS[{self.var()} & 7]", "null", "arr"])
        return self.pick([
            lambda: f"via({self.pick(['plus', 'plus', 'minus', 'FN[' + self.var() + ' & 3]'])}, {given()}, {e()})", lambda: f"{self.pick(['plus', 'minus', 'FN[' + self.var() + ' & 3]'])}.call({given()}, {args(self.r.randrange(4))})",
            lambda: f"FN[{self.var()} & 3].apply({given()}, {listed()})", lambda: f"{self.pick(['bnd', 'bnd2', 'BN[' + self.var() + ' & 1]'])}({args(self.r.randrange(3))})", lambda: f"plus(...{self.pick(['TRIO', 'TRIO', 'LISTS[' + self.var() + ' & 7]', 'arr'])})",
            lambda: f"fmt(own.call({self.pick(['ob', 'ob2', 'dict', shape()])}, {self.pick([chr(39) + 'x' + chr(39), 'KEYS[' + self.var() + ' & 7]'])}))", lambda: f"new Pm({e()}).go({e()})", lambda: f"PM.go({e()})",
            lambda: f"keyed({self.pick(['ob', 'ob', shape(), 'dict'])}, {self.pick(['SYM', 'SYM', chr(39) + 'x' + chr(39), 'KEYS[' + self.var() + ' & 7]'])})", lambda: f"ob[SYM]", lambda: f"(ob[SYM] = {e()})", lambda: f"{shape()}[SYM]",
            lambda: f"{shape()}.{self.pick(['x', 'y', 'q', 'length', 'sum'])}", lambda: f"({shape()}.{self.pick(['x', 'y', 'x'])} = {e()})", lambda: f"fmt({shape()}[KEYS[{self.var()} & 7]])", lambda: f"({shape()}[KEYS[{self.var()} & 3]] = {e()})",
            lambda: f"(dict['k' + ({self.var()} & 31)] = {e()})", lambda: f"dict['k' + ({self.var()} & 31)]", lambda: f"(dict['k' + ({self.var()} & 7)] ??= {e()})", lambda: f"Object.keys({self.pick(['dict', 'ob', 'ob2', shape()])}).length",
            lambda: f"new F({e()}).p", lambda: f"new H({e()}, 1).own()", lambda: f"off.m({e()})", lambda: f"(off.p = {e()})", lambda: f"off.p", lambda: f"new H({e()}).add({e()})", lambda: f"new Fs[{self.var()} & 1]().bump()", lambda: f"(F.has({self.pick(['off', 'ob', shape()])}) ? 1 : 2)", lambda: f"F.peek({self.pick(['off', 'off', shape(), a()])})",
            lambda: f"fwd({e()}, {e()})", lambda: f"fwd({e()})", lambda: f"all({', '.join(e() for _ in range(self.r.randrange(4)))})", lambda: f"all(...{self.pick(['arr', '[1, , 2]', 'arr.slice(0, 2)', '[]', 'st'])}, {e()})", lambda: f"tail2({e()}, {e()})", lambda: f"both({self.pick(['all', 'cnt', 'dflt', 'fwd', 'rest'])}, {e()})", lambda: f"[...arr.slice(0, 3), {e()}].length", lambda: f"[{e()}, ...[{e()}, {e()}]][{i()}]",
            lambda: f"kind({a()})", lambda: f"kind({text()}[{i()}])", lambda: f"({text()}[{i()}] {self.pick(['===', '!==', '<', '>=', '==', '>'])} {self.pick([chr(39) + 'b' + chr(39), chr(39) + 'é' + chr(39), text() + '[' + i() + ']', chr(39) + 'ab' + chr(39), chr(39) + chr(39)])} ? 1 : 2)", lambda: f"{text()}.codePointAt({i()})", lambda: f"{text()}.charCodeAt({i()} & 63)", lambda: f"String.fromCharCode(97 + ({e()} & 511)).length", lambda: f"kind(String.fromCharCode(97 + ({self.var()} & 3)))", lambda: f"({text()}.charAt({i()}) + {self.var()}).length",
            lambda: f"({text()}.slice({i()}, 9) + {text()}.slice({i()})).length", lambda: f"fmt({text()} + {a()})", lambda: f"(str + {text()}).charCodeAt({i()})", lambda: f"fmt({{ ...{self.pick(['ob', 'ob2', shape(), 'dict', 'arr', 'str', 'off'])}, x: {e()}, w: 1 }})", lambda: f"fmt((({{ x, ...r }}) => r)({self.pick(['ob', 'ob2', shape(), 'dict'])}))", lambda: f"({self.pick(['ob', 'ob2', 'off', shape(), 'arr'])} instanceof {self.pick(['V', 'W', 'F', 'H', 'Object', 'Array', 'P'])} ? 1 : 2)", lambda: f"({self.pick([chr(39) + 'x' + chr(39), chr(39) + 'q' + chr(39), 'SYM', 'KEYS[' + self.var() + ' & 7]'])} in {self.pick(['ob', 'ob2', 'dict', shape()])} ? 1 : 2)",
            lambda: f"{text()}.{self.pick(['indexOf', 'includes', 'startsWith', 'lastIndexOf', 'endsWith'])}({self.pick([chr(39) + 'b' + chr(39), a(), text() + '.slice(1, 3)'])}, {e()})", lambda: f"fmt({text()}.{self.pick(['slice', 'substring', 'substr'])}({e()}, {e()}))", lambda: f"arr.{self.pick(['indexOf', 'includes', 'at', 'lastIndexOf'])}({e()})", lambda: f"arr.{self.pick(['join()', 'slice(1).length', 'toReversed()[0]'])}", lambda: f"fmt({self.pick(['String', 'Number', 'parseInt', 'parseFloat', 'Array.isArray', 'Number.isInteger'])}({a()}))", lambda: f"(({self.var()} | 0).toString({self.pick(['', '16', '2'])}).length)",
            lambda: f"({a()} ? 1 : 2)", lambda: f"(!{a()} ? {e()} : 3)", lambda: f"({a()} === {a()} ? 1 : 2)", lambda: f"({a()} !== {a()} ? {e()} : 0)", lambda: f"count({self.var()} & 15)", lambda: f"('n' + {self.var()} + {text()}.length).length", lambda: f"`${{{self.var()} | 0}}${{{self.var()}}}`",
            # Texts whose length is known before they are made, and calls that are made once for the same operands.
            lambda: f"('k' + ({e()} | 0)).length", lambda: f"fmt(`a${{{e()} | 0}}-${{{e()} | 0}}`)", lambda: f"fmt(({e()} | 0) + ':' + {text()} + {self.var()})", lambda: f"(`${{{text()}}}${{{e()} | 0}}`.length + String({e()} | 0).length)", lambda: f"fmt(({e()} | 0).toString() + {self.pick([text() + '[' + i() + ']', a()])})",
            lambda: f"({text()}.slice({e()} | 0, {e()} | 0).length + {text()}.substring({e()} & 31, {e()} & 31).length)", lambda: f"fmt({text()}.{self.pick(['slice', 'substring'])}({i()} - 3, {i()}) + ({self.var()} | 0))", lambda: f"({self.pick(['texts[1]', 'TXT', chr(39) + ' ab ' + chr(39)])}.{self.pick(['trim()', 'toUpperCase()', 'padStart(9)', 'repeat(2)', 'trimEnd()'])}).length",
            # Stacks, holes that get filled, and what `switch` does with names.
            lambda: f"(st.push({e()}) * 10 + st.length)", lambda: f"(+st.pop() || st.length)", lambda: f"({self.pick(['arr', 'st', 'LISTS[4]', 'TRIO'])}.slice().pop())", lambda: f"(a => {{ for (let k = 0; k < 9; k += {self.pick(['1', '2', '4'])}) a[k] = {e()}; return a.length + a.push({self.var()}) + (+a.pop() || 0) + (4 in a); }})({self.pick(['new Array(9)', 'new Array(4)', '[1, , 3]', '[]', 'arr.slice()'])})",
            lambda: f"kind({self.pick([text() + '.slice(0, 3)', chr(39) + 'ab' + chr(39) + ' + ' + chr(39) + 'c' + chr(39), text() + '[' + i() + ']', a()])})",
            lambda: f"fmt({self.template(e, text)})", lambda: f"fmt({self.template(e, text)})", lambda: f"({self.template(e, text)}).length",
            # Questions about objects: of one shape or many, with the same constructor or name or others.
            lambda: f"({self.pick(['ob', 'ob2', shape(), given(), a()])} instanceof {self.pick(['V', 'V', 'W', 'P', 'F', 'Object', 'Array', '[V, W, P][' + self.var() + ' & 1]'])} ? {e()} : 2)", lambda: f"(typeof {self.pick([a(), given(), 'id', 'arr'])} {self.pick(['===', '!=='])} '{self.pick(['object', 'function', 'undefined', 'string', 'symbol'])}' ? {e()} : 3)",
            lambda: f"({self.pick([chr(39) + 'x' + chr(39), chr(39) + 'sum' + chr(39), chr(39) + 'length' + chr(39), 'KEYS[' + self.var() + ' & 7]'])} in {self.pick(['ob', 'ob2', shape(), shape(), 'arr', 'dict', 'id'])} ? {e()} : 4)", lambda: f"(Object.hasOwn({self.pick(['ob', 'ob2', shape(), 'arr', 'dict', 'str'])}, {self.pick([chr(39) + 'x' + chr(39), chr(39) + 'length' + chr(39), chr(39) + 's3' + chr(39), 'KEYS[' + self.var() + ' & 7]'])}) ? 5 : {e()})",
        ])()
    # Regular expressions, which keep a position and what they matched last.
    def regexp(self, e):
        r, t = f"REX[{self.var()} & 15]", self.pick(["str", "TXT", f"String({e()})", f"(str + {self.var()})", f"TXT.slice({self.index()})"])
        return self.pick([f"({r}.test({t}) ? 1 : 2)", f"{r}.lastIndex", f"({r}.exec({t}) || {{ index: -1 }}).index", f"({t}.match({r}) || []).length", f"{t}.search({r})",
            f"{t}.replace({r}, '<$1$&>').length", f"{t}.replace({r}, 'é').length", f"{t}.replace({r}, (m, a) => m.length + {e()}).length", f"{t}.split({r}).length", f"RegExp.$1.length",
            f"[...{t}.matchAll(new RegExp({r}, 'g'))].length", f"(({r}.exec({t}) || [])[1] ?? 'none').length", f"/(\\d)(?<n>\\w)?/.test({t}) + RegExp.$1.length"])
    # Array methods with a callback, which may have statements, change the array or be used in several places.
    def callback(self, d):
        x, i = self.name("x"), self.name("n"); saved, labels, self.labels = self.vars, self.labels, []
        self.vars = saved + [x]; self.loop += 1; self.cost += 4 ** self.loop
        body = self.expr(d + 1)
        if self.chance(.3): body = f"{x} {self.pick(['>', '<', '===', '&', '%'])} {self.expr(d + 2)}"
        extra = self.pick([f"{i}", f"{i} & 1", f"arr.length"]) if self.chance(.3) else None
        if self.chance(.25):
            before = self.stmt() if self.depth < 3 else ""
            change = self.pick(["", "", "", f"if ({i} === 1) arr[2] = {self.lit()};", f"if ({i} === 2 && arr.length > 3) arr.length = 3;", f"if (arr.length < 9) arr.push({x});", f"if ({i} === 0) delete arr[1];", f"if ({x} === {self.lit()}) throw {x};"])
            f = f"({x}, {i}) => {{ {before} {change} return {body}; }}"
        else: f = f"({x}, {i}) => {extra + ' ? ' + body + ' : ' + x if extra else body}"
        f2 = f"(s, {x}, {i}) => {self.pick(['s + ', 's - ', 's ^ ', 's, '])}({body})"
        self.vars, self.labels = saved, labels; self.loop -= 1
        xs = self.pick(["arr", "arr", "arr", "[1, 2, 3]", "[1.5, 2]", "[1, , 3]", "[3, 1, 2, 5, 4]", "[ob.x, ob2.y]", "arr.slice(0, 4)", "['a', 'b', 'a']"])
        if self.chance(.15) and self.shared: f = self.pick(self.shared)
        this = self.pick(["", "", "", "", ", ob"])
        return self.pick([
            f"{xs}.map({f}{this}).length", f"({xs}.map({f}{this})[{self.pick(['0', '1', '2'])}])", f"{xs}.filter({f}{this}).length", f"({xs}.some({f}{this}) ? 1 : 2)", f"({xs}.every({f}) ? 1 : 2)",
            f"{xs}.find({f})", f"{xs}.findIndex({f}{this})", f"{xs}.reduce({f2}, {self.lit()})", f"{xs}.reduce({f2})", f"{xs}.map({f}).reduce({f2}, 0)", f"({xs}.forEach({f}), {self.var()})",
            f"{xs}.slice().sort((p, q) => {self.pick(['p - q', 'q - p', 'p > q ? 1 : -1', '(p & 3) - (q & 3)', 'p < q'])})[{self.pick(['0', '1'])}]", f"each({xs}, {f})", f"{xs}.map({f}).filter((y) => y > {self.lit()}).length"])
    def index(self): return self.pick([self.pick(["0", "1", "2", "5"]), f"{self.var()} & 7", self.var(), f"{self.var()} | 0", f"{self.var()} % 5"])
    def obj(self): return self.pick(["ob", "ob", "ob2", "ob3", "new P(%s)" % self.lit(), "new W(1, %s, 3)" % self.lit()])
    def cond(self): return self.pick([self.expr(1), f"{self.var()} {self.pick(['<', '>', '<=', '>=', '===', '!=='])} {self.expr(2)}", f"{self.var()} & 1"])

    # --- statements ---
    def block(self, n=None):
        self.depth += 1; mark = len(self.vars)
        out = [self.stmt() for _ in range(n or self.r.randrange(1, 4))]
        del self.vars[mark:]; self.depth -= 1
        return "{ " + " ".join(out) + " }"
    def stmt(self):
        self.cost += max(1, 4 ** self.loop)
        c = self.r.randrange(52 if self.depth < 4 else 16)
        if c >= 48: return self.iterator_stmt()
        if c >= 44: return self.table_stmt()
        if c >= 40: return self.newer_stmt()
        if c < 4:
            e = self.expr(k="a" if self.chance(.2) else "n"); v = self.name("v"); self.vars.append(v); return f"let {v} = {e};"
        if c < 9: return f"{self.var()} = {self.expr(k='a' if self.chance(.12) else 'n')};" if self.vars else ";"
        if c == 9: return f"arr[{self.index()}] = {self.expr()};"
        if c == 10: return f"{self.pick(['ob', 'ob2', 'ob'])}.{self.pick(['x', 'y', 'x', 'q', 'both', 'z'])} = {self.expr()};"
        if c == 11: return self.pick([f"arr.push({self.expr()});", "arr.pop();", f"ta[{self.index()}] = {self.expr()};", f"tf[{self.index()}] = {self.expr()};", f"tu[{self.index()}] = {self.expr()};", "ob = ob2;", f"ob3 = new V({self.expr()}, 1);", "arr.length = 3;"])
        if c == 12: return self.pick([f"clo.set({self.expr()});", f"G0 = {self.expr()};", f"G2 = {self.expr()};", "OBJ.x = OBJ.x + 1 | 0;", f"str += {self.expr()};"]) if self.loop == 0 or self.chance(.5) else "clo.inc();"
        if c == 13 and self.labels: return f"if ({self.cond()}) {self.pick(['break', 'continue'])}{self.pick(['', ' ' + self.pick(self.labels)])};"
        if c == 14 and self.chance(.5): return f"if ({self.cond()}) return {self.expr()};"
        if c == 15 and self.chance(.3): return f"if ({self.cond()}) throw {self.pick([self.expr(), 'new Error(1)', 'new TypeError(' + self.var() + ')'])};"
        if c < 22: return f"if ({self.cond()}) {self.block()}" + (f" else {self.block()}" if self.chance(.5) else "")
        if c < 30 and self.loop < 3:
            i, l = self.name("i"), self.name("L"); self.loop += 1; self.labels.append(l); self.vars.append(i)
            n = self.r.randrange(1, 9); form = self.r.randrange(7)
            if form == 0: head = f"for (let {i} = 0; {i} < {n}; {i}++)"
            elif form == 1: head = f"for (let {i} = {n}; {i} >= 0; {i}--)"
            elif form == 2: head = f"for (let {i} = 0; {i} < arr.length && {i} < 20; {i} += {self.pick(['1', '2', '3'])})"
            elif form == 3: head = f"for (const {i} of {self.pick(['[1, 2.5, 3]', 'arr.slice(0, 4)', 'gen(4)', '[ob.x, ob2.y]', "'aé𝒳b'", "str", "new Set([1, 2.5, 2, 1])", "new Set(arr).keys()", "new Map([[1, 2], [3.5, 'x']]).values()", 'arr.slice(0, 6).keys()'])})"
            elif form == 6:
                k = self.name("k")
                head = f"for (const [{i}, {k}] of {self.pick(['new Map([[1, 2], [2.5, 3], [4, 5]])', '[1, 2.5, 3].entries()', '[[1, 2], [3, 4, 5], [6]]', 'Object.entries(ob)', 'new Map([[ob.x, 1]]).entries()', 'new Set([5, 6]).entries()', '[...mp]', 'new Map(mp)'])})"
            elif form == 4: head = f"for (let {i} = 0x7ffffffa, k{i} = 0; k{i} < {n}; {i}++, k{i}++)"
            else: head = f"for (let {i} = 0.5; {i} < {n}; {i} += 1.25)"
            # The loop variable is read only, so that loops end.
            self.vars.pop(); alias = self.name("v"); self.vars.append(alias)
            body = self.block(); self.vars.pop(); self.loop -= 1; self.labels.pop()
            return f"{l}: {head} {{ let {alias} = {i}; {body[1:-1]} }}"
        if c < 32 and self.loop < 3:
            w, l = self.name("w"), self.name("L"); self.loop += 1; self.labels.append(l)
            body = self.block(); self.loop -= 1; self.labels.pop()
            return self.pick([f"let {w} = {self.r.randrange(1, 7)}; {l}: while ({w}-- > 0) {body}", f"let {w} = 0; {l}: do {body} while (++{w} < {self.r.randrange(1, 6)});"])
        if c < 35:
            x = self.name("e"); labels = self.labels
            t = self.block(); self.vars.append(x); h = self.block(); self.vars.pop()
            f = f" finally {self.block(1)}" if self.chance(.35) else ""
            return f"try {t} catch ({x}) {{ {x} = {self.pick([x, 'fmt(' + x + ')', x + '.message'])}; {h[1:-1]} }}{f}"
        if c == 35:
            cases = " ".join(f"case {k}: {self.stmts_in_case()} {'break;' if self.chance(.7) else ''}" for k in range(self.r.randrange(2, 5)))
            return f"switch ({self.pick([self.var() + ' & 3', self.var()])}) {{ {cases} default: {self.stmts_in_case()} }}"
        if c == 36:
            f, p = self.name("h"), self.name("p"); saved, self.vars, self.labels, l = self.vars, self.vars + [p], [], self.labels
            loop, self.loop = self.loop, max(1, self.loop); e = self.expr(1); self.vars, self.labels, self.loop = saved, l, loop
            return f"const {f} = {p} => {e}; {self.var()} = {f}({self.expr(1)});" if self.vars else ";"
        if c == 37: return self.pick([f"ob = {{ x: {self.expr()}, y: {self.expr()} }};", f"ob2 = {{ y: 1, x: {self.expr()}, q: 2 }};", f"ob = new W({self.expr()}, 2, 1);", f"[{self.var()}, {self.var()}] = [{self.expr()}, {self.expr()}];"]) if self.vars else ";"
        if c == 38: return f"log += fmt({self.expr()}) + ',';" if self.loop < 2 else ";"
        return f"{self.var()} = {self.expr()};" if self.vars else ";"
    def newer_stmt(self):
        if self.loop >= 3 or not self.vars: return f"delete {self.pick(['ob2.q', 'dict.k3', 'ob.z', 'dict.k7'])};"
        k = self.name("k"); self.loop += 1; labels, self.labels = self.labels, []; self.vars.append(k)
        body = self.block(); self.vars.pop(); self.loop -= 1; self.labels = labels
        change = self.pick(["", "", f"delete ob2.q;", f"if ({k} === 'x') delete dict.k9;", f"if ({k} === 'k3') dict.k33 = 1;", "ob2.late = 1;"])
        return self.pick([
            f"for (let {k} in {self.pick(['ob', 'ob2', 'ob2', 'SH[' + self.var() + ' & 15]', 'dict', 'arr', 'off', 'Object.create(ob2)'])}) {{ if (++fuel > 3000) break; {change} {body[1:-1]} }}",
            f"for (let {k} of texts[{self.var()} & 3].slice(0, 9)) {{ if ({k} === {self.pick([chr(39) + 'c' + chr(39), chr(39) + ',' + chr(39), chr(39) + 'x' + chr(39)])}) {{ {self.var()} += 1; continue; }} {body[1:-1]} }}",
            f"switch (str[{self.index()}]) {{ case 'a': {self.block(1)} break; case 'b': {self.block(1)} case 'c': {self.block(1)} break; default: {self.block(1)} }}",
            self.large_switch(),
            f"{{ const {k} = (n) => n < 2 ? {self.var()} : {k}(n - 1) + 1; {self.var()} = {k}({self.var()} & 7); }}",
        ])
    def large_switch(self):
        """A table with holes, shared bodies and cases that fall through, for ints and whatever else comes."""
        v = self.var(); start = self.pick([0, 0, 1, -20]); step = self.pick([1, 1, 2]); cases = ''
        for i in range(self.pick([12, 70, 110])): cases += f"case {start + i * step}: " + ('' if i % 7 == 3 else f"{v} = ({v} ^ {i}) | 0; " + ('' if i % 5 == 4 else 'break; '))
        return f"switch ({self.pick([v + ' & 63', v + ' & 127', v, self.expr(1)])}) {{ {cases} {self.pick(['', 'default: ' + self.block(1)])} }}"
    def table_stmt(self):
        """Objects and arrays used as tables, with names and numbers that come and go, and BigInts of a few limbs."""
        if not self.vars: return "sp[5000] = 1;"
        v = self.var(); at = f"({v} & 15) * {self.pick(['1', '3', '1000', '5000', '1e8'])}"; w = f"'w' + ({v} & 31)"; big = self.pick(['1n', '31n', '-7n', '(2n ** 63n)', '(2n ** 64n)', '(-(2n ** 65n))', '(10n ** 30n)'])
        return self.pick([
            f"dict[{w}] = {self.expr()};", f"dict[{w}] = {self.expr()};", f"delete dict[{w}];", f"{v} = dict[{w}] || {w} in dict;", f"for (let k = 0; k < 40; k++) {{ dict['d' + k] = k; if (k > 5) delete dict['d' + (k - 5)]; }}",
            f"sp[{at}] = {self.expr()};", f"sp[{at}] = {self.expr()};", f"delete sp[{at}];", f"{v} = sp[{at}];", f"{v} = sp[String({at})];", f"sp.length = ({v} & 3) * 2000;", "sp.reverse();", f"sp.forEach((x, k) => {{ {v} = k; if (k === 3000) delete sp[5000]; }});",
            f"{{ let n = 0; for (const k in sp) {{ if (++n > 40) break; log += k; if (k === '1000') delete sp[3000]; }} }}", f"Object.defineProperty(sp, {self.pick(['2', '3000'])}, {{ value: {self.lit()}, writable: false, enumerable: {self.pick(['true', 'false'])}, configurable: true }});",
            f"big = BigInt.asIntN({self.pick(['64', '65', '128', '200'])}, big {self.pick(['+', '-', '*', '&', '|', '^'])} {big}); {v} = Number(big % 1009n);", f"big = big {self.pick(['>>', '<<'])} BigInt({v} & 63) & (1n << 190n) - 1n; {v} = String(big).length;", f"{v} = [big < {big}, big == {big}, -big > 5n, big === big + 0n].join('');",
            f"{{ const o = Object.{self.pick(['seal', 'freeze', 'preventExtensions'])}({{ ...ob2 }}); delete o.q; o.x = {self.expr()}; o.fresh = 1; {v} = fmt(o); }}", f"{{ const o = {{ x: {self.expr()}, y: 1, z: 2 }}; delete o.z; {self.pick(['', 'o.w = 3;', 'delete o.x;'])} o.z = 5; {v} = fmt(o); }}",
            f"{v} = ({v} | 0).toString({self.pick(['2', '8', '10', '16', '36'])});", f"{v} = new Proxy(ob, {{ {self.pick(['', 'get: (t, k) => t[k],', 'has: () => true,'])} }}).x;", f"{v} = ob instanceof {self.pick(['V', 'W', 'P'])};",
        ])
    def inside(self, names, n=None):
        """Statements of a function of its own, that may use `names` besides what is around it."""
        saved, self.vars, labels, self.labels = self.vars, self.vars + names, self.labels, []
        out = " ".join(self.stmt() for _ in range(n or self.r.randrange(0, 3))); self.vars, self.labels = saved, labels
        return out
    def generator(self):
        p, q, l = self.name("p"), self.name("q"), self.name("l"); got = self.pick(["", "", f"{l} = "]); E = lambda: self.expr(1, self.pick("nna")); S = lambda n=None: self.inside([l], n)
        head = self.pick([f"for (let {q} = 0; {q} < {self.r.randrange(1, 9)}; {q}++)", f"for (let {q} = {p} & 7; {q} >= 0; {q}--)", f"for (const {q} of {self.pick(['TRIO', 'gen(5)', 'arr.slice(0, 5)', 'new Set([1, 2, 1])'])})"])
        loop = f"{head} {{ {S()} {self.pick(['', f'if ({q} & 1) '])}{got}yield {self.pick([q, l, E()])}; {S()} }}"
        body = self.pick([loop, loop, f"{got}yield {E()}; {loop}", f"{loop} yield {l};", f"try {{ {loop} }} catch (e) {{ {got}yield fmt(e); }} finally {{ {S()} }}", f"try {{ {loop} }} finally {{ {l} = 1; }}", f"yield {E()}; {S()} yield {l}; yield {E()};", f"yield* gen({q.replace('q', '')} & 3); {loop}"])
        return f"(function* ({p}) {{ let {l} = {E()}; {body} return {l}; }})({self.expr(1)})"
    def iterator(self):
        k = self.r.randrange(0, 9); r = lambda: self.pick([f"{{ value: {self.expr(1)}, done: false }}", f"{{ value: {self.expr(1)}, done: false }}", f"{{ done: {self.pick(['0', 'undefined', 'false'])}, value: this.n }}", f"{{ value: this.n }}", "{ get value() { return G2; } }"])
        end = self.pick(["{ value: undefined, done: true }", "{ done: true }", "{ done: 1, value: 5 }", "ob"]); ret = self.pick(["", "", f", return() {{ {self.inside([])} return {{}}; }}"])
        return f"{{ n: 0, [Symbol.iterator]() {{ return this; }}, next({self.pick(['', 'x = 3', '...x'])}) {{ {self.inside([])} if (this.n++ >= {k}) return {end}; {self.pick(['', f'if (this.n & 1) return {r()};'])} return {r()}; }}{ret} }}"
    def iterator_stmt(self):
        """Iterators written in JavaScript: generators and objects with a `next`, stepped by loops, patterns and calls."""
        if self.loop >= 2 or not self.vars: return "G2 = [...gen(3)].length;"
        self.loop += 1; g, x, r = self.name("g"), self.name("x"), self.name("r"); is_gen = self.chance(.6); make = self.generator() if is_gen else self.iterator()
        v = self.var(); body = self.inside([x]); go = lambda it: f"for (let {x} of {it}) {{ if (++fuel > 300) break; {body} {self.pick(['', f'if ({self.cond()}) break;', f'if ({x} > 9) continue; {v} = {x};'])} }}"
        self.loop -= 1
        return self.pick([f"{{ const {g} = () => ({make}); {go(g + '()')} {go(g + '()')} }}", f"{{ const {g} = {make}; {go(g)} {go(g)} }}", f"{{ {go('(' + make + ')')} }}",
            f"{{ const {g} = {make}; let {r}; while (!({r} = {g}.next({self.pick(['', self.expr(1)])})).done && ++fuel < 300) {{ let {x} = {r}.value; {body} }} {v} = {r}.value; }}",
            f"{{ const {g} = {make}, [{x}, {r} = 4{self.pick(['', ', ...rest'] if is_gen else [''])}] = {g}; {v} = {x}; log += fmt({r}); }}",
            f"{{ const {g} = {make}; {v} = {g}.next(1).value; log += fmt({g}.next(2)); {go(g)} }}"])
    def stmts_in_case(self): return self.block(self.r.randrange(1, 3))

    def function(self):
        f = self.name("f"); self.vars = ["a", "b", "c"]; self.loop = self.depth = 0; self.cost = 1; self.labels = []
        extra = self.pick(["", "", "", " if (arguments.length > 9) return 0;", " 'use strict';"])
        body = " ".join(self.stmt() for _ in range(self.r.randrange(2, 8))); ret = self.expr()
        self.funcs.append((f, self.cost))
        return f"function {f}(a, b, c) {{{extra} {body} return {ret}; }}"
    # A small function of two short texts and two ints, always of these types: what it makes is made in place, in cells from the free lists.
    def maker(self):
        # Now and then of two bytes for each character, or of one that is no ASCII.
        fixed = lambda: self.pick([""] * 24 + ["€", "é", "𝒳"]) + "ABCDEFGHIJKLMNOPQRSTUVWXYZ"[:self.pick([0, 0, 1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 15])]
        part = lambda: self.pick(["s", "s", "t", "n", "n", "m", "(n & 7)", "(m + 5)", "-m", "s.length", "t.slice(1)", "s.slice(0, 3)", "s[0]"])
        template = lambda: "`" + fixed() + "".join("${" + part() + "}" + fixed() for _ in range(self.pick([1, 1, 2, 2, 3]))) + "`"
        added = lambda: f"'{fixed()}' + " + " + ".join(self.pick([part, part, lambda: f"'{fixed()}'"])() for _ in range(self.pick([1, 2, 3])))
        text = lambda: self.pick([template, template, template, added])()
        body = self.pick([text, text, text, text, text, lambda: f"{{ const o = {{ x: {text()}, y: {part()} }}; KEEP = o; return o.x + o.y; }}", lambda: f"{{ const l = [{part()}, {text()}]; l.push({part()}); KEEP = l; return l[1] + l[0] + l[2]; }}",
            lambda: f"{{ let r = {text()}; r += {part()}; r += {text()}; return r; }}", lambda: f"String({self.pick(['n', 'm', '-n'])})", lambda: f"(s + t).{self.pick(['slice', 'substring'])}({self.r.randrange(4)}, {self.r.randrange(4, 20)})"])()
        return f"(s, t, n, m) => {body}"
    def program(self):
        out = [PRELUDE, "let log = '', arr, ob, ob2, ob3, ta, tf, tu, clo, str, mp, st, off, dict, sp, big, fuel = 0;",
               # Small things that live, with gaps between them where what is made next goes: a write that misses its cell hits one of them. Not
               # to be had by constant collection, under which machine code gets no free cells and leaves every allocation to Rust:
               # fuzz.py sets MANY to 0 there, as each of them takes long.
               "const MANY = 1; let KEPT = []; function gaps(r) { KEPT = []; for (let i = 0; i < (MANY ? 400 : 20); i++) KEPT.push({ s: 'keep' + i % 90, t: 'the longer one ' + i % 90, a: [i, i], o: { v: i } }); for (let i = r & 1; i < KEPT.length; i += 2) KEPT[i] = null; let g = null; for (let i = 0; i < (MANY ? 1200 : 20); i++) { g = { g, i, s: 'g' + i, l: 'garbage of the larger sort ' + i }; if (i % 50 === 0) g = null; } }",
               "function intact() { for (let i = 0; i < KEPT.length; i++) { const k = KEPT[i]; if (k !== null && (k.s !== 'keep' + i % 90 || k.t !== 'the longer one ' + i % 90 || k.a.length !== 2 || k.a[0] !== i || k.o.v !== i)) return 'OVERWRITTEN ' + i; } return 'intact'; }",
               # Many calls of one maker between live neighbours; what it made is read only after all were made.
               "let KEEP; const SHORT = Array.from({ length: 21 }, (_, i) => 'abcdefghijklmnopqrstuvwxyz'.slice(0, i)), SIZES = [1, 10, 100, 1000, 10000, 100000, 1000000, 10000000, 100000000];",
               "function near(f, r) { gaps(r); const got = []; let h = 0; for (let i = 0; i < (MANY ? 400 : 40); i++) got.push(f(SHORT[i % 21], SHORT[(i >> 2) % 11], SIZES[i % 9] * (1 + i % 7), i % 200)); for (let i = 0; i < got.length; i++) { const s = got[i]; h = h * 31 + s.length | 0; for (let k = 0; k < s.length; k++) h = h * 31 + s.charCodeAt(k) | 0; } return h + ' ' + got[r + 13] + ' ' + intact(); }",
               "function reset() { log = ''; arr = [1, 2, 3, 4.5, 5]; ob = new V(1, 2); ob2 = { y: 3, x: 4 }; ob3 = new V(0.5, -1); ta = new Int32Array(8); tf = new Float64Array(8); tu = new Uint8Array(6); clo = mk(3); str = 'abcab'; mp = new Map([[1, 2], ['x', 3], [2.5, 'y']]); st = new Set([1, 'a']); off = new H(4); dict = {}; sp = []; big = 7n; fuel = 0; G0 = 1; G1 = 2.5; G2 = 0; OBJ.x = 1; }"]
        n = self.r.randrange(2, 6)
        out += [self.function() for _ in range(n)]
        phases = []
        for f, cost in self.funcs:
            pools = [", ".join(self.pick(INTS) for _ in range(5)), ", ".join(self.pick(EDGE) for _ in range(6)), ", ".join(self.pick(EDGE + OTHER + ["ob", "arr"]) for _ in range(6))]
            rounds = max(6, min(40, 25000 // max(cost, 1)))
            out.append(f"{{ reset(); gaps({self.r.randrange(2)}); const pools = [[{pools[0]}], [{pools[1]}], [{pools[2]}]]; let out = ''; for (let i = 0; i < {rounds * 3}; i++) {{ const p = pools[i < {rounds} ? 0 : i < {rounds * 2} ? 1 : 2]; let r;"
                       f" try {{ r = fmt({f}(p[i % p.length], p[(i * 3 + 1) % p.length], p[(i + 2) % p.length])); }} catch (e) {{ r = '!' + fmt(e) + (e instanceof Error ? e.stack.split('\\n').slice(0, 3).join('|') : ''); }}"
                       f" out += r + (i % 16 === 15 ? '\\n' : ' '); if (arr.length > 60) arr = [1, 2]; if (str.length > 200) str = 'ab'; if (mp.size > 50) mp.clear(); if (st.size > 50) st.clear(); fuel = 0; }} print('{f}', out, fmt(ob), fmt(arr), fmt(ta), fmt(tf), fmt(tu), fmt(clo.get()), fmt(dict), Object.keys(sp).join() + sp.length, fmt(sp), big, fmt(off), fmt(off.own()), log.length, log.slice(0, 300), fmt([G0, G2]), intact()); }}")
        for _ in range(2):
            f = self.name("m"); out.append(f"const {f} = {self.maker()}; for (let r = 0; r < 4; r++) print('{f}', near({f}, r & 1));")
        return "\n".join(out)

def program(seed): return Gen(seed).program()
if __name__ == "__main__":
    import sys; print(program(int(sys.argv[1])))
