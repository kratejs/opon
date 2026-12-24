//! Bytecode whose functions are decoded when they are first called.

use opon::{
    CatchResultExt, Context, Ctx, Function, Module, Object, Promise, Runtime, WriteOptions,
};
use opon_bytecode::serialize;

fn with<R>(f: impl FnOnce(Ctx) -> R) -> R {
    let rt = Runtime::new().unwrap();
    Context::full(&rt).unwrap().with(f)
}
fn compile(source: &str, options: WriteOptions) -> Vec<u8> {
    with(|ctx| {
        let module = Module::declare(ctx.clone(), "main.js", source);
        module.catch(&ctx).unwrap().write(options).unwrap()
    })
}
fn stripped() -> WriteOptions {
    WriteOptions {
        strip_source: true,
        ..Default::default()
    }
}
/// Loads and runs a module and hands its exports to `f`.
fn run<R>(bytes: &[u8], f: impl for<'js> FnOnce(&Ctx<'js>, Object<'js>) -> R) -> R {
    with(|ctx| {
        // SAFETY: written by `write`, or changed where the test says so.
        let module = unsafe { Module::load(ctx.clone(), bytes) };
        let (module, promise) = module.catch(&ctx).unwrap().eval().unwrap();
        promise.finish::<()>().catch(&ctx).unwrap();
        f(&ctx, module.namespace().unwrap())
    })
}

const SOURCE: &str = "
    let count = 0;
    export function tail() { return new Error('here').stack; }
    export function late(a, b = 2) {
        const inner = (x) => { try { null.x } catch (e) { return x + e.message.length } };
        switch (a) { case 1: return 'one'; case 2: return 'two'; case 3: return 'three';
            case 4: return 'four'; case 5: return `t${inner(b) > 0}`; }
        return [1, 'x', null, -5n, { a, b, count: ++count }];
    }
    export class C { #p = 4; static s = 'st'; get p() { return this.#p } m() { return tail.name } }
    export function* gen() { yield* [1, 2]; return 3 }
    export async function later() { await null; return late(5) }
    export function see(name) { return eval(name) }
    export const list = [3, 1, 2].sort((a, b) => a - b);
    export default (a, b, c) => a;
";

#[test]
fn functions_run_when_they_are_decoded_late() {
    let check = "(m) => {
        const text = [m.late(1), m.late(5), m.late(9).length, m.late(9)[4].count, m.C.s,
            new m.C().p, new m.C().m(), [...m.gen()].join(), m.see('count'), m.list.join(),
            m.default.length, m.default.name, m.late.length, m.late.name, m.C.name,
            typeof m.see('gen')];
        try { m.C() } catch (e) { text.push(e.message) }
        try { m.see('missing') } catch (e) { text.push(e.name) }
        return text.join('|');
    }";
    let expected = "one|ttrue|5|2|st|4|tail|1,2|2|1,2,3|3|default|1|late|C|function|\
                    Class constructor C cannot be invoked without 'new'|ReferenceError";
    for with_text in [true, false] {
        let options = if with_text {
            WriteOptions::default()
        } else {
            stripped()
        };
        let bytes = compile(SOURCE, options);
        run(&bytes, |ctx, exports| {
            let check: Function = ctx.eval(check).unwrap();
            let text: String = check.call((exports.clone(),)).catch(ctx).unwrap();
            assert_eq!(text, expected);
            let stack: String = exports
                .get::<_, Function>("tail")
                .unwrap()
                .call(())
                .unwrap();
            assert!(stack.contains("tail (main.js:3:"), "{stack}");
        });
        // Writing decodes what was not used yet, and gives the same again.
        with(|ctx| {
            // SAFETY: written by `write`.
            let module = unsafe { Module::load(ctx.clone(), &bytes) }.unwrap();
            let again = module.write(WriteOptions::default()).unwrap();
            // Without the text its lines are gone, too.
            assert!(again == bytes || !with_text);
        });
    }
}

#[test]
fn bytes_of_the_program_are_not_copied() {
    let bytes: &'static [u8] = compile(SOURCE, stripped()).leak();
    with(|ctx| {
        // SAFETY: written by `write`.
        let module = unsafe { Module::load_static(ctx.clone(), bytes) }.unwrap();
        let (module, promise) = module.eval().unwrap();
        promise.finish::<()>().unwrap();
        let late: Function = module.get("late").unwrap();
        assert_eq!(late.call::<_, String>((5,)).unwrap(), "ttrue");
    });
}

#[test]
fn imports_that_nobody_reads() {
    let bytes = compile(
        "import { a, b as c } from 'lib'; export const x = a",
        stripped(),
    );
    with(|ctx| {
        Module::declare(ctx.clone(), "lib", "export const a = 1, b = 2").unwrap();
        // SAFETY: written by `write`.
        let module = unsafe { Module::load(ctx.clone(), &bytes) };
        let (module, promise) = module.catch(&ctx).unwrap().eval().catch(&ctx).unwrap();
        promise.finish::<()>().unwrap();
        assert_eq!(module.get::<_, i32>("x").unwrap(), 1);
    });
}

/// Damage is an error at once, wherever it is.
#[test]
fn damage() {
    let bytes = compile("export function f(a) { return a.b + 1 }", stripped());
    with(|ctx| {
        for at in 0..bytes.len() {
            let mut bad = bytes.clone();
            bad[at] ^= 1 << (at % 8);
            for bad in [&bad[..], &bytes[..at]] {
                // SAFETY: refused before anything runs.
                let error = unsafe { Module::load(ctx.clone(), bad) };
                assert!(error.catch(&ctx).is_err_and(|e| e.is_exception()), "{at}");
            }
        }
    });
}

/// With a right checksum, a function with an operand out of range is found
/// out when it is called. Everything else works.
#[test]
fn forged_functions_throw() {
    let source = "
        export function bad(a) { return a.b.c.d.e }
        export const kinds = { *gen() { yield 77001 }, async later() { return 77002 } };
        export class K { constructor() { this.x = 77003 } }
        export function good() { return 5 }";
    let bytes = compile(source, stripped());
    let mut found = [0; 4];
    // The first function is the module itself; its neighbours follow.
    for at in 22..bytes.len() {
        let mut forged = bytes.clone();
        // No register, name or constant is that large.
        forged[at] = 0x7F;
        serialize::seal(&mut forged);
        let Ok(program) = serialize::read(&forged) else {
            continue;
        };
        let functions = &program.unit.functions;
        let broken: Vec<_> = (0..functions.len())
            .filter(|&i| functions.check(i).is_err())
            .collect();
        let [index] = broken[..] else { continue };
        let name = functions
            .head(index)
            .name
            .map(|n| program.unit.names.get(n).to_vec());
        let name = String::from_utf8(name.unwrap_or_default()).unwrap();
        let call = match &*name {
            "bad" => "m => m.bad({})",
            "gen" => "m => m.kinds.gen().next()",
            "later" => "m => m.kinds.later()",
            "K" => "m => new m.K",
            _ => continue,
        };
        run(&forged, |ctx, exports| {
            let good: Function = exports.get("good").unwrap();
            assert_eq!(good.call::<_, i32>(()).unwrap(), 5);
            let call: Function = ctx.eval(call).unwrap();
            for _ in 0..3 {
                let args = (exports.clone(),);
                let result = if name == "later" {
                    let promise: Promise = call.call(args).catch(ctx).unwrap();
                    promise.finish::<()>().catch(ctx)
                } else {
                    call.call::<_, ()>(args).catch(ctx)
                };
                let error = result.unwrap_err().to_string();
                assert!(error.contains("The bytecode is"), "{name} at {at}: {error}");
            }
        });
        found[["bad", "gen", "later", "K"]
            .iter()
            .position(|n| *n == name)
            .unwrap()] += 1;
    }
    assert!(found.iter().all(|&n| n > 0), "{found:?}");
}
