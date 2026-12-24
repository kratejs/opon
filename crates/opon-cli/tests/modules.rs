//! Finding modules, as Node does. What is expected here is what Node prints.

mod common;
use common::Directory;

fn packages() -> Directory {
    Directory::new(&[
        (
            "package.json",
            r##"{"name": "root", "imports": {"#int": "./int.ts", "#ext": "plain"}}"##,
        ),
        ("int.ts", "export const int: number = 42"),
        ("data.json", r#"{"k": [1, 2]}"#),
        (
            "node_modules/plain/package.json",
            r#"{"name": "plain", "main": "lib"}"#,
        ),
        (
            "node_modules/plain/lib.js",
            "exports.name = 'plain'; exports.f = () => __dirname.split('/').pop()",
        ),
        (
            "node_modules/esm/package.json",
            r#"{"name": "esm", "type": "module",
                "exports": {".": "./lib/main.js", "./sub/*": "./lib/*.js", "./hidden/*": null}}"#,
        ),
        (
            "node_modules/esm/lib/main.js",
            "import * as me from 'esm'; export default 'esm'; export const self = () => me.default;",
        ),
        ("node_modules/esm/lib/a.js", "export default 'sub-a'"),
        (
            "node_modules/dual/package.json",
            r#"{"exports": {"import": "./i.mjs", "require": "./r.cjs"}}"#,
        ),
        ("node_modules/dual/i.mjs", "export const how = 'import'"),
        ("node_modules/dual/r.cjs", "exports.how = 'require'"),
        (
            "node_modules/@s/p/index.js",
            "module.exports = function p() { return 'scoped' }",
        ),
    ])
}

#[test]
fn packages_are_found() {
    let d = packages();
    d.write(
        "main.mjs",
        "import plain, { name } from 'plain';
         import esm, { self } from 'esm';
         import a from 'esm/sub/a';
         import { how } from 'dual';
         import p from '@s/p';
         import { int } from '#int';
         import ext from '#ext';
         import data from './data.json' with { type: 'json' };
         console.log(name, plain.f(), esm, self(), a, how, p(), int, ext === plain, data);",
    );
    d.run(&["main.mjs"])
        .prints("plain plain esm esm sub-a import scoped 42 true { k: [ 1, 2 ] }");
}

#[test]
fn missing_modules_have_codes() {
    let d = packages();
    let code =
        "for (const s of ['./no.js', 'nopkg', 'esm/hidden/x', 'esm/zip', './node_modules', '#none',
                    './b%2fc.js', 'ftp://x/y'])
            await import(s).then(() => console.log(s), e => console.log(e.name, e.code));";
    d.run(&["-e", code]).prints(
        "Error ERR_MODULE_NOT_FOUND\n\
         Error ERR_MODULE_NOT_FOUND\n\
         Error ERR_PACKAGE_PATH_NOT_EXPORTED\n\
         Error ERR_PACKAGE_PATH_NOT_EXPORTED\n\
         Error ERR_UNSUPPORTED_DIR_IMPORT\n\
         TypeError ERR_PACKAGE_IMPORT_NOT_DEFINED\n\
         TypeError ERR_INVALID_MODULE_SPECIFIER\n\
         Error ERR_UNSUPPORTED_ESM_URL_SCHEME",
    );
}

#[test]
fn import_meta() {
    let d = Directory::new(&[
        ("dir/a b.mjs", "const m = import.meta; const last = s => s.split('/').pop();
          console.log(last(m.url), last(m.filename), last(m.dirname), m.main, last(m.resolve('./x y.js')));"),
        ("main.mjs", "import './dir/a b.mjs'; import './dir/a%20b.mjs'; console.log(import.meta.main)"),
    ]);
    d.run(&["main.mjs"])
        .prints("a%20b.mjs a b.mjs dir false x%20y.js\ntrue");
}

#[test]
fn commonjs() {
    let d = packages();
    d.write(
        "m.js",
        "module.exports = [__filename.split('/').pop(), module.parent === require.main]",
    );
    d.write("dir/index.js", "module.exports = 'index'");
    d.write(
        "one.js",
        "exports.a = 1; exports.two = require('./two').b; exports.c = 3",
    );
    d.write("two.js", "exports.b = require('./one').a");
    d.write("await.mjs", "await 0");
    d.write(
        "main.js",
        "console.log(require('./m'), require('./data'), require('./dir'), require('./one'));
         console.log(this === module.exports, require.main === module, module.id, typeof exports);
         console.log(require('dual').how, require('esm').default, module.children.length);
         for (const f of ['./missing', './await.mjs']) try { require(f) } catch (e) { console.log(e.code) }
         var local = 1; console.log(typeof globalThis.local, typeof require('os').open);",
    );
    d.run(&["main.js"]).prints(
        "[ 'm.js', true ] { k: [ 1, 2 ] } index { a: 1, two: 1, c: 3 }\n\
         true true . object\n\
         require esm 6\n\
         MODULE_NOT_FOUND\n\
         ERR_REQUIRE_ASYNC_MODULE\n\
         undefined function",
    );
}

#[test]
fn commonjs_from_modules() {
    let d = Directory::new(&[
        (
            "a.cjs",
            "exports.x = 1; Object.defineProperty(exports, 'y', { value: 2 }); console.log('ran')",
        ),
        ("b.cjs", "module.exports = require('./a.cjs')"),
        (
            "m.mjs",
            "import b, { x, y } from './b.cjs'; import * as a from './a.cjs'; console.log(b === a.default, x, y)",
        ),
    ]);
    d.run(&["m.mjs"]).prints("ran\ntrue 1 2");
}

#[test]
fn kinds_of_program() {
    let d = Directory::new(&[
        (
            "esm.js",
            "import { platform } from 'qjs:os'; console.log(typeof require, this, platform.length > 0)",
        ),
        (
            "tla.js",
            "const p = Promise.resolve(42);\nconsole.log(await p)",
        ),
        ("cjs.js", "console.log(typeof require, this); return"),
        ("sloppy.js", "await = 42 // import\nconsole.log(await)"),
        ("typed/package.json", r#"{"type": "module"}"#),
        ("typed/x.js", "console.log(typeof require)"),
        ("broken.js", "import * as _ from 'dummy'\nawait = 42"),
        (
            "bang.js",
            "#!/usr/bin/env opon\nconsole.log(typeof module, new Error().stack.includes('bang.js:2:'))",
        ),
        ("ends.js", "}); console.log(1); (function () {"),
    ]);
    d.run(&["esm.js"]).prints("undefined undefined true");
    d.run(&["tla.js"]).prints("42");
    d.run(&["cjs.js"]).prints("function {}");
    d.run(&["sloppy.js"]).prints("42");
    d.run(&["typed/x.js"]).prints("undefined");
    d.run(&["bang.js"]).prints("object true");
    d.run(&["broken.js"]).fails(&["SyntaxError", "broken.js:2"]);
    d.run(&["ends.js"]).fails(&["SyntaxError"]);
    d.run(&["--script", "cjs.js"]).fails(&["SyntaxError"]);
    d.run(&["-m", "typed/x.js"]).prints("undefined");
}
