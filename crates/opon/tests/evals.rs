//! Short code compiled at run time.

use opon::{CatchResultExt, Context, Runtime};

/// The parts of a function made from strings have to be sound on their own:
/// neither may close the other, or hide it in a comment.
#[test]
fn parts_of_dynamic_functions() {
    let rt = Runtime::new().unwrap();
    Context::full(&rt).unwrap().with(|ctx| {
        let source = r#"
            const make = (...parts) => { try { return String(new Function(...parts)(2, 3)) } catch (e) { return e.name } };
            const text = (...parts) => new Function(...parts).toString();
            [make('a', 'b', 'return a + b'), make('a, b', 'return a * b'), make('return 7'), make(),
             make('a = 4', 'return a'), make('...r', 'return r.length'), make('{ length }', 'return length'),
             make('a //', 'return a'), make('/* a */ b', 'return b'), make('a', 'return a //'), make('a', '// }\nreturn a'),
             make('a', 'return a /* } */'), make('', '"use strict"; return typeof this'), make('', 'return typeof this'),
             make('a = `)`', 'return a'), make('a', 'return "}{" + a'), make('a', 'return /}/.test("}") + a'),
             make('/*', '*/){ return 1'), make('a){ return 1 } function f(', 'return 2'), make('', '} function f() {'),
             make('', '}, function () {'), make('a', 'let a'), make('a, a', '"use strict"'), make('a = 1', '"use strict"'),
             make('`', '`'), make('a', '{'), make('a', '}'), make('(', ')'), make('a = function () {', '}'), make('-->', ''),
             make('', '-->\nreturn 5'), make('a = super.x', ''), make('', 'await 1'), make('a = await', 'return typeof a'),
             text('a', 'b', 'return a') === 'function anonymous(a,b\n) {\nreturn a\n}'].join()"#;
        let got: String = ctx.eval(source).catch(&ctx).unwrap();
        let want = "5,6,7,undefined,2,2,undefined,2,2,2,2,2,undefined,object,2,}{2,3,\
                    SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,\
                    SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,\
                    5,SyntaxError,SyntaxError,number,true";
        assert_eq!(got, want);
    });
}

/// Names of one script are not those of the next, whatever became of it.
#[test]
fn names_are_not_mixed_up() {
    let rt = Runtime::new().unwrap();
    Context::full(&rt).unwrap().with(|ctx| {
        let source = r#"
            let all = '';
            for (let i = 0; i < 60; i++) {
                const name = 'v' + i % 7, other = 'w' + i % 11;
                try { (0, eval)(`let ${name} = ; ${other}`) } catch (e) { all += e.name[0] }
                all += (0, eval)(`(${name} => { const ${other} = ${i}; return ${other} + ${name} })(1)`) - i;
                all += eval(`const ${other} = i; typeof ${name} + ${other}`) === 'undefined' + i;
                all += new Function(name, other, `return ${name} + ${other}`)(i, 1) - i;
            }
            all"#;
        let got: String = ctx.eval(source).catch(&ctx).unwrap();
        assert_eq!(got, "S1true1".repeat(60));
    });
}

/// Constants are looked for in one way while there are few and in another when
/// there are more. Each has to be found again on both sides of that.
#[test]
fn constants_are_found_again() {
    let rt = Runtime::new().unwrap();
    Context::full(&rt).unwrap().with(|ctx| {
        for count in [1, 7, 8, 9, 10, 11, 30] {
            let source = format!(
                r#"(() => {{
                const items = Array.from({{ length: {count} }}, (_, i) => i % 3 ? `${{i}}.25` : `"text ${{i}}"`);
                const list = [...items, "-0", "0.5", ...items, ...items.toReversed(), "0", "0.5"];
                const f = new Function("id", "return [" + list.map((x) => "id(" + x + ")") + "]");
                const want = list.map((x) => (0, eval)(x));
                const got = f((x) => x);
                return got.length === want.length && got.every((x, i) => Object.is(x, want[i]))
                }})()"#
            );
            assert!(ctx.eval::<bool, _>(source).catch(&ctx).unwrap(), "{count}");
        }
    });
}
