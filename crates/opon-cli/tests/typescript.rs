//! TypeScript by erasing its types. What is expected here is what Node prints.

mod common;
use common::Directory;

#[test]
fn types_are_erased() {
    let d = Directory::new(&[
        (
            "int.ts",
            "export const int: number = 42; export type T = string; interface I { a: 1 }",
        ),
        (
            "a.mts",
            "import type { T } from './int.ts';
             import { type T as U, int } from './int.ts';
             export function f<A extends number>(this: void, a: A, b?: string): Array<A> {
                 let x = a as A; return [x!, x satisfies A];
             }
             export abstract class Q<T> {
                 declare foo: string; private y: T | undefined; abstract m(): void; readonly z = 1;
             }
             console.log(f(int), class extends Q<U> { m() {} }.length);",
        ),
        (
            "c.cts",
            "const x: number = 1; module.exports = { x, r: typeof require };",
        ),
        (
            "main.ts",
            "import c from './c.cts'; import './a.mts'; console.log(c);",
        ),
    ]);
    d.run(&["main.ts"])
        .prints("[ 42, 42 ] 0\n{ x: 1, r: 'function' }");
}

#[test]
fn positions_are_those_of_the_file() {
    let source = "type A = { x: number };\ninterface B extends A { y?: string }\n\n\
                  function fail(n: number, m?: Array<string>): never {\n    \
                  throw new RangeError(`n ${n}`);\n}\nfail(1);\n";
    let d = Directory::new(&[("t.ts", source)]);
    d.run(&["t.ts"]).fails(&[
        "t.ts:5\n    throw new RangeError(`n ${n}`);\n          ^\n",
        "RangeError: n 1\n    at fail (t.ts:5:11)\n    at t.ts:7:1\n",
    ]);
}

#[test]
fn syntax_errors() {
    let d = Directory::new(&[("t.ts", "const x = 1;\nconst y: number = = 2;")]);
    d.run(&["t.ts"]).fails(&[
        "t.ts:2\nconst y: number = = 2;\n                  ^\n",
        "SyntaxError",
    ]);
}

#[test]
fn enums_need_transform_types() {
    let source = "enum E { A, B = 5, C, D = 'd' }
        class K { constructor(public a: number, private readonly b = 2) {} sum() { return this.a + this.b } }
        console.log(E, E[5], new K(1).sum());";
    let d = Directory::new(&[("t.ts", source)]);
    d.run(&["t.ts"]).fails(&[
        "TypeScript enum is not supported in strip-only mode",
        "ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX",
    ]);
    d.run(&["--transform-types", "t.ts"])
        .prints("{ '0': 'A', '5': 'B', '6': 'C', A: 0, B: 5, C: 6, D: 'd' } B 3");
}

#[test]
fn packages_come_without_types() {
    let d = Directory::new(&[
        ("node_modules/p/index.ts", "export const a: number = 1"),
        (
            "node_modules/p/package.json",
            r#"{"exports": "./index.ts"}"#,
        ),
        ("m.mjs", "import 'p'"),
    ]);
    d.run(&["m.mjs"])
        .fails(&["ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING"]);
}
