//! Functions of large programs, which are compiled when they are first called.
//! They have to do what those of small programs do, which are compiled at once.

use opon::context::EvalOptions;
use opon::{CatchResultExt, Context, Function, Module, Object, Runtime, WriteOptions};

/// Each is a script whose last expression is a string.
const PROGRAMS: &[&str] = &[
    // Captured variables of every kind, before and after their declarations.
    "let a = 1; const b = 2; var c = 3; class D { static x = 4; m() { return a + b + c + D.x } }
     function early() { try { return late_let } catch (e) { return e.name + ': ' + e.message } }
     const first = early(); let late_let = 5;
     function deep(p) { const q = p + 1; return function middle(r) { const s = q * 2;
         return (t) => { a += t; return [p, q, r, s, t, a, late_let, middle.name].join() } } }
     [first, early(), new D().m(), deep(1)(2)(3), deep(4)(5)(6), a].join('|')",
    // `this`, `arguments`, `new.target`, parameters and `super` through arrows.
    "function args(a, b = a + 1, ...rest) { const f = () => [arguments.length, a, b, rest.length].join();
         return f() }
     function mapped(a, b) { arguments[0] = 'changed'; const read = () => a + b; return read() + arguments.length }
     function F() { const t = () => new.target === F; this.r = t() }
     class A { constructor(v) { this.v = v } get g() { return this.v + 1 } static s() { return this.name } }
     class B extends A { #p = 7; field = (() => this.v * 10)(); constructor() { const init = () => super(3); init();
             this.q = (() => this.#p + super.g)() } #m() { return this.#p } m() { return this.#m() + super.g } }
     const o = { __proto__: { hi() { return 'proto' } }, hi() { return (() => super.hi() + '!')() } };
     const b = new B();
     [args(1), args(1, 2, 3, 4), mapped('x', 'y'), new F().r, b.field, b.q, b.m(), B.s(), o.hi()].join('|')",
    // `this` of a derived constructor, before and after `super()`.
    "class E extends Object { constructor(early) {
         const look = () => { try { return typeof this } catch (e) { return e.name + ' from an arrow' } };
         const before = look(); const start = () => { super(); return 'started' };
         if (early) { return { before, after: look() } } const s = start(); this.all = [before, s, look()].join() } }
     class N extends null { constructor() { const look = () => { return () => { return this } }; look()() } }
     let thrown; try { new N() } catch (e) { thrown = e.name }
     [new E(false).all, new E(true).before, new E(true).after, thrown].join('|')",
    // Names of functions, strictness, and what `toString` shows.
    "const named = function inner(n) { return n ? inner(n - 1) + 1 : typeof inner };
     const anon = (first, second) => { return [first, second].length + anon.length };
     function strict() { 'use strict'; try { undeclared_variable = 1 } catch (e) { return e.name } return 'no error' }
     function sloppy() { undeclared_variable2 = 1; return typeof undeclared_variable2 + (this === globalThis) }
     class Shown { constructor(one, two) { this.a = one; this.b = two } get longer() { return 'a body that is long enough' } }
     [named(3), named.name, anon(1, 2), anon.name, strict(), sloppy(), Shown.length, Shown.name, strict.toString().length,
      Shown.toString().slice(0, 13), Object.getOwnPropertyDescriptor(Shown.prototype, 'longer').get.toString().slice(0, 12)].join('|')",
    // Generators, async functions, destructuring, loops with closures.
    "function* gen({ a, b: [c] = [2] }, ...more) { let x = yield a; try { yield c + x } finally { yield more.length } }
     const g = gen({ a: 1 }, 5, 6); const seen = [g.next().value, g.next(10).value, g.return(9).value, g.next().value];
     function loops() { const fs = []; for (let i = 0; i < 3; i++) { let j = i * 2; fs.push(() => i + j++) }
         for (const k of [7, 8]) fs.push(function () { return k }); return fs.map((f) => f() + f()).join() }
     async function later(x) { const y = await x; for await (const z of [y, 1]) { if (z) return z + y } }
     globalThis.answer = 'none'; later(Promise.resolve(4)).then((v) => { globalThis.answer = String(v) });
     [seen.join(), loops(), later.constructor.name, Object.prototype.toString.call(gen)].join('|')",
    // Code that finds variables by name, and functions in blocks.
    "function outer(p) { let hidden = 'h'; function look(name) { return eval(name) } function add() { eval('var added = 5'); return added }
         return [look('p'), look('hidden'), add(), typeof added].join() }
     function using(o) { with (o) { return (() => { return x + (typeof y === 'undefined' ? 'no y' : y) })() } }
     function block(flag) { if (flag) { function hoisted() { return 'hoisted ' + flag } } return typeof hoisted + (flag ? hoisted() : '') }
     [outer('P'), using({ x: 1 }), using({ x: 1, y: 2 }), block(true), block(false)].join('|')",
    // Errors know where they come from; templates and regular expressions are made once.
    "function tag(s) { return s } function site() { return tag`a${1}b` } function fail() { return null.property }
     function where() { try { fail() } catch (e) { return e.stack.split('\\n').length > 1 && /fail/.test(e.stack) } }
     function repeated(a) { const re = /(\\d+)-(?<n>\\w)/y; return a.replace(re, '$2') + /x{2,}/.source }
     function many(a) { switch (a) { case 1: return 'a'; case 2: return 'b'; case 3: return 'c'; case 4: return 'd';
         case 5: { let z = a; return (() => { return z + 'e' })() } default: return many(a - 1) } }
     [site() === site(), where(), repeated('12-q'), many(1), many(7)].join('|')",
];

/// Comments that nothing sees but the parser.
fn filler() -> String {
    "// This makes the program longer, without changing what it does.\n".repeat(700)
}

fn run(source: &str) -> (String, String) {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    let text = ctx.with(|ctx| {
        let mut options = EvalOptions::default();
        options.strict = false;
        let text = ctx.eval_with_options::<String, _>(source, options);
        text.catch(&ctx).unwrap()
    });
    while rt.execute_pending_job().unwrap() {}
    let answer = "typeof answer === 'string' ? answer : ''";
    (text, ctx.with(|ctx| ctx.eval(answer).unwrap()))
}

#[test]
fn late_functions_do_the_same() {
    for program in PROGRAMS {
        // At the end, as sources and positions would differ.
        let long = format!("{program}\n{}", filler());
        assert_eq!(run(&long), run(program), "{program}");
    }
}

#[test]
fn errors_come_at_once() {
    let rt = Runtime::new().unwrap();
    Context::full(&rt).unwrap().with(|ctx| {
        for bad in [
            "let a; let a",
            "return super.x",
            "for (const x of []) { await 1 }",
            "class A { m() { return this.#missing } }",
            "/(/",
            "break",
        ] {
            let source = format!(
                "{} function never() {{ {bad} /* {} */ }}",
                filler(),
                "-".repeat(60)
            );
            let error = ctx
                .eval::<(), _>(source)
                .catch(&ctx)
                .unwrap_err()
                .to_string();
            assert!(error.contains("SyntaxError"), "{bad}: {error}");
        }
    });
}

#[test]
fn modules_can_be_written() {
    let source = format!(
        "{} import {{ base }} from 'lib'; let n = base; export function up(by) {{ n += by; return (() => {{ return n }})() }}
         export class K {{ static #c = 2; static twice(x) {{ return [1, 2].map((y) => y * x * K.#c).join() }} }}
         export default function () {{ return new Error('here').stack }}",
        filler()
    );
    let rt = Runtime::new().unwrap();
    let write = |source: Option<&str>, bytes: &[u8]| {
        Context::full(&rt).unwrap().with(|ctx| {
            Module::declare(ctx.clone(), "lib", "export const base = 40").unwrap();
            let module = match source {
                Some(source) => Module::declare(ctx.clone(), "main.js", source),
                // SAFETY: written by `write`.
                None => unsafe { Module::load(ctx.clone(), bytes) },
            };
            let module = module.catch(&ctx).unwrap();
            // Before anything runs, so that all is still to be compiled.
            let written = module.write(WriteOptions::default()).unwrap();
            let (module, promise) = module.eval().catch(&ctx).unwrap();
            promise.finish::<()>().catch(&ctx).unwrap();
            assert_eq!(
                module
                    .get::<_, Function>("up")
                    .unwrap()
                    .call::<_, i32>((2,))
                    .unwrap(),
                42
            );
            let k: Object = module.get("K").unwrap();
            ctx.globals().set("K", k).unwrap();
            let twice = ctx.eval::<String, _>("K.twice(3)");
            assert_eq!(twice.catch(&ctx).unwrap(), "6,12");
            let stack: String = module
                .get::<_, Function>("default")
                .unwrap()
                .call(())
                .unwrap();
            assert!(stack.contains("main.js:703:"), "{stack}");
            written
        })
    };
    let bytes = write(Some(&source), &[]);
    write(None, &bytes);
}

/// Functions are compiled wherever they are called, also with little stack left.
#[test]
fn deep_recursion() {
    let rt = Runtime::new().unwrap();
    Context::full(&rt).unwrap().with(|ctx| {
        let nested = format!("{}1{}", "(".repeat(900), ")".repeat(900));
        let source = format!(
            "function nested() {{ let deep = {nested}; return deep }}
             const fs = []; for (let i = 0; i < 40; i++) fs.push((0, eval)(
                 `(f${{i}} => {{ let some_longer_name = f${{i}} + 1; return some_longer_name }})`));
             // Each level is a call from Rust, which takes native stack.
             function level(n) {{ let made = 0; try {{ [1].forEach(function visit() {{ made = level(n + 1) }}) }}
                 catch (e) {{ if (!(e instanceof RangeError)) throw e; return n + nested() - 1 + last(1) }} return made }}
             function last(a) {{ const text = 'only called at the bottom of the stack'; return text.length * 0 + a - 1 }}
             level(0) > 50 && nested() === 1 {}",
            filler().replacen("//", ";//", 1)
        );
        assert!(ctx.eval::<bool, _>(source).catch(&ctx).unwrap());
    });
}
