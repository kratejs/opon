//! The shape of the tree: flags, spans, erasure and module tables.

use opon_syntax::ast::*;
use opon_syntax::names::{Names, known};
use opon_syntax::{
    ErrorKind, EvalContext, LineColumn, ParseOptions, SyntaxError, line_column, parse,
    parse_function, parse_wtf8,
};

fn options(typescript: bool, kind: SourceKind) -> ParseOptions {
    ParseOptions {
        kind,
        typescript,
        ..ParseOptions::default()
    }
}

fn script(source: &str) -> Program {
    parse(
        source,
        &mut Names::new(),
        &options(false, SourceKind::Script),
    )
    .unwrap()
}

fn fails(source: &str, options: &ParseOptions) -> SyntaxError {
    match parse(source, &mut Names::new(), options) {
        Ok(_) => panic!("accepted: {source}"),
        Err(e) => e,
    }
}

/// The function in the last statement.
fn function(program: &Program) -> &Function {
    match &program.body.last().unwrap().kind {
        StmtKind::Function(f) => f,
        StmtKind::Expr(e) => match &e.kind {
            ExprKind::Function(f) => f,
            ExprKind::Paren(inner) => match &inner.kind {
                ExprKind::Function(f) => f,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn text(source: &str, span: Span) -> &str {
    &source[span.start as usize..span.end as usize]
}

// -- function flags ---------------------------------------------------------

fn flags_of(source: &str) -> String {
    let program = script(source);
    show(function(&program).flags)
}

fn show(f: FnFlags) -> String {
    [
        (f.uses_this, "this"),
        (f.uses_arguments, "arguments"),
        (f.uses_super, "super"),
        (f.uses_new_target, "new.target"),
        (f.uses_direct_eval, "eval"),
        (f.has_with, "with"),
    ]
    .iter()
    .filter(|(set, _)| *set)
    .map(|(_, name)| *name)
    .collect::<Vec<_>>()
    .join(" ")
}

#[test]
fn flags_reach_through_arrows_only() {
    for (source, expected) in [
        ("function f() {}", ""),
        ("function f() { this }", "this"),
        ("function f() { return () => () => this }", "this"),
        ("function f() { return function () { this } }", ""),
        ("function f() { return (a = this) => a }", "this"),
        (
            "function f() { return (a = arguments, [b]) => a }",
            "arguments",
        ),
        ("function f() { return async (a = this) => a }", "this"),
        (
            "function f() { return async x => new.target }",
            "new.target",
        ),
        (
            "function f() { (this, 1); async(arguments) }",
            "this arguments",
        ),
        ("function f() { return { arguments } }", "arguments"),
        ("function f() { return { arguments: 1 } }", ""),
        ("function f() { x.arguments }", ""),
        ("function f() { [arguments] = [] }", "arguments"),
        ("function f(a = this) {}", "this"),
        ("function f() { return function () { eval('') } }", "eval"),
        ("function f() { return class { x = eval('') } }", "eval"),
        ("function f() { return class { x = this } }", ""),
        ("function f() { return class { [this] = 1 } }", "this"),
        ("function f() { (eval)('') }", "eval"),
        ("function f() { (0, eval)('') }", ""),
        ("function f() { eval?.('') }", ""),
        ("function f() { with (a) (b); }", "with"),
        ("function f() { with (a) b; return (c) => c }", "with"),
        ("function f() { return function () { with (a) b } }", ""),
    ] {
        assert_eq!(flags_of(source), expected, "{source}");
    }
}

#[test]
fn arrows_know_what_their_own_parameters_use() {
    assert_eq!(
        flags_of("((a = this, b = arguments) => 1)"),
        "this arguments"
    );
    assert_eq!(flags_of("(async (a = eval('')) => 1)"), "eval");
    let program = script("this; (() => this); (x) => 1");
    assert_eq!(show(program.flags), "this");
    assert_eq!(show(function(&program).flags), "");
}

#[test]
fn methods_and_super() {
    let program = script("({ m() { return () => super.x } })");
    let StmtKind::Expr(e) = &program.body[0].kind else {
        panic!()
    };
    let ExprKind::Object(members) = &e.kind else {
        panic!()
    };
    let ObjectMember::Method { function, .. } = &members[0] else {
        panic!()
    };
    assert_eq!(show(function.flags), "super");
    assert_eq!(show(program.flags), "");
}

// -- spans ------------------------------------------------------------------

#[test]
fn function_spans_are_to_string_text() {
    for (source, expected, body) in [
        ("  function f(a) { b }  ", "function f(a) { b }", "{ b }"),
        (" async function* f() {} ", "async function* f() {}", "{}"),
        (" (a, b) => a + b ;", "(a, b) => a + b", "a + b"),
        (" async x => { x } ;", "async x => { x }", "{ x }"),
        ("(function () {})", "function () {}", "{}"),
    ] {
        let program = script(source);
        let f = function(&program);
        assert_eq!(text(source, f.span), expected);
        assert_eq!(text(source, f.body_span), body);
    }
}

#[test]
fn class_spans() {
    let source =
        " class A extends B { constructor() {} static async *m() {} get [x]() {} static y = 1 }";
    let program = script(source);
    let StmtKind::Class(class) = &program.body[0].kind else {
        panic!()
    };
    assert_eq!(text(source, class.span), source.trim());
    let constructor = class.constructor.as_ref().unwrap();
    assert_eq!(constructor.kind, FnKind::DerivedConstructor);
    assert_eq!(text(source, constructor.span), "constructor() {}");
    let mut texts = Vec::new();
    for member in &class.members {
        match &member.kind {
            ClassMemberKind::Method { function, .. } => texts.push(text(source, function.span)),
            ClassMemberKind::Field { init: Some(f), .. } => texts.push(text(source, f.span)),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(texts, ["async *m() {}", "get [x]() {}", "1"]);
}

#[test]
fn error_positions() {
    let source = "a;\r\nb;\u{2028}'é😀' c";
    let error = fails(source, &ParseOptions::default());
    let at = error.position(source.as_bytes());
    assert_eq!(at, LineColumn { line: 3, column: 7 });
    let at = |offset| {
        let p = line_column(b"a\rb\r\nc\nd", offset);
        (p.line, p.column)
    };
    assert_eq!(at(0), (1, 1));
    assert_eq!(at(2), (2, 1));
    assert_eq!(at(4), (2, 3));
    assert_eq!(at(5), (3, 1));
    assert_eq!(at(99), (4, 2));
}

// -- expressions ------------------------------------------------------------

fn expression(source: &str) -> Expr {
    let mut program = script(source);
    match program.body.pop().unwrap().kind {
        StmtKind::Expr(e) => e,
        other => panic!("{other:?}"),
    }
}

#[test]
fn parentheses_are_kept_only_where_observable() {
    for source in [
        "(a)",
        "((a))",
        "(function () {})",
        "(class {})",
        "(() => 1)",
        "(a?.b)",
    ] {
        let e = expression(source);
        assert!(matches!(e.kind, ExprKind::Paren(_)), "{source}");
        assert_eq!(e.span, Span::new(0, source.len() as u32));
    }
    for source in [
        "(1)",
        "(a.b)",
        "(a + b)",
        "(function f() {})",
        "([a])",
        "(a())",
    ] {
        assert!(
            !matches!(expression(source).kind, ExprKind::Paren(_)),
            "{source}"
        );
    }
}

#[test]
fn named_and_direct_eval() {
    let named = |source| match expression(source).kind {
        ExprKind::Assign { named, .. } | ExprKind::AssignLogical { named, .. } => named,
        ref other => panic!("{other:?}"),
    };
    assert!(named("a = 1"));
    assert!(named("a ??= 1"));
    assert!(!named("(a) = 1"));
    assert!(!named("a.b = 1"));
    let direct = |source| match expression(source).kind {
        ExprKind::Call { direct_eval, .. } => direct_eval,
        ExprKind::OptionalChain(ref e) => match e.kind {
            ExprKind::Call { direct_eval, .. } => direct_eval,
            ref other => panic!("{other:?}"),
        },
        ref other => panic!("{other:?}"),
    };
    assert!(direct("eval(a)"));
    // Parentheses keep the reference.
    assert!(direct("(eval)(a)"));
    assert!(!direct("(0, eval)(a)"));
    assert!(!direct("eval?.(a)"));
    assert!(!direct("a.eval(a)"));
}

#[test]
fn literals() {
    let number = |source| match expression(source).kind {
        ExprKind::Number(n) => n,
        ref other => panic!("{other:?}"),
    };
    assert_eq!(number("1_000.5e1"), 10005.0);
    assert_eq!(number("0x1F"), 31.0);
    assert_eq!(number("0b1_01"), 5.0);
    assert_eq!(number("017"), 15.0);
    assert_eq!(number("089.5"), 89.5);
    assert_eq!(number(".5"), 0.5);
    assert_eq!(number("9007199254740993"), 9007199254740992.0);
    // Rounds to even, with a sticky bit far to the right.
    assert_eq!(number("0x20000000000001"), 9007199254740992.0);
    assert_eq!(
        number("0x200000000000010000000000000001"),
        9007199254740994.0 * 2f64.powi(64)
    );
    assert_eq!(number(&format!("0x{}", "f".repeat(300))), f64::INFINITY);

    let bigint = |source| match &expression(source).kind {
        ExprKind::BigInt(digits) => digits.to_string(),
        other => panic!("{other:?}"),
    };
    assert_eq!(bigint("1_000n"), "1000");
    assert_eq!(
        bigint("0xffffffffffffffffffffn"),
        "1208925819614629174706175"
    );
    assert_eq!(bigint("0b0n"), "0");
    assert_eq!(bigint("0x3b9aca00n"), "1000000000");
}

#[test]
fn strings_and_templates() {
    let mut names = Names::new();
    let source = "'a\\u{1F600}\\x41\\\r\nb\\0'; `x\r\n\\n${1}\\u{61}`; '\\ud83d\\ude00'; '\\udead'";
    let program = parse(source, &mut names, &ParseOptions::default()).unwrap();
    let string = |i: usize| match &program.body[i].kind {
        StmtKind::Expr(e) => match &e.kind {
            ExprKind::String(name) => names.utf16(*name),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let units = |s: &str| s.encode_utf16().collect::<Vec<_>>();
    assert_eq!(string(0), units("a😀Ab\0"));
    assert_eq!(string(2), units("😀"));
    assert_eq!(string(3), [0xDEAD]);
    let StmtKind::Expr(e) = &program.body[1].kind else {
        panic!()
    };
    let ExprKind::Template(t) = &e.kind else {
        panic!()
    };
    let parts: Vec<_> = t
        .quasis
        .iter()
        .map(|q| {
            (
                names.str(q.cooked.unwrap()).unwrap(),
                names.str(q.raw).unwrap(),
            )
        })
        .collect();
    assert_eq!(parts, [("x\n\n", "x\n\\n"), ("a", "\\u{61}")]);
}

#[test]
fn raw_surrogates_in_source() {
    // "\ud83d" escaped, then a raw low surrogate: one character.
    let source = b"'\\ud83d\xED\xB8\x80'; '\xED\xA0\x80'";
    let mut names = Names::new();
    let program = parse_wtf8(source, &mut names, &ParseOptions::default()).unwrap();
    let StmtKind::Expr(e) = &program.body[0].kind else {
        panic!()
    };
    let ExprKind::String(name) = e.kind else {
        panic!()
    };
    assert_eq!(names.str(name), Some("😀"));
    assert!(parse_wtf8(b"\xED\xA0\x80", &mut names, &ParseOptions::default()).is_err());
}

#[test]
fn regexps_are_collected_once() {
    let source = "a = (b = /x/g) => /[/]/; c / d / e";
    let mut names = Names::new();
    let ts = options(true, SourceKind::Script);
    for options in [&ParseOptions::default(), &ts] {
        let program = parse(source, &mut names, options).unwrap();
        let found: Vec<_> = program
            .regexps
            .iter()
            .map(|r| text(source, r.span))
            .collect();
        assert_eq!(found, ["/x/g", "/[/]/"]);
    }
    // The first attempt at an arrow function is abandoned here.
    let source = "a ? (/x/) : b => /y/";
    let program = parse(source, &mut names, &ts).unwrap();
    assert_eq!(program.regexps.len(), 2);
}

#[test]
fn annex_b_if_function_is_a_block() {
    let program = script("if (a) function f() {}");
    let StmtKind::If { then, .. } = &program.body[0].kind else {
        panic!()
    };
    let StmtKind::Block(block) = &then.kind else {
        panic!()
    };
    assert!(matches!(block.body[0].kind, StmtKind::Function(_)));
}

#[test]
fn html_comments_are_optional() {
    let source = "a <!-- b\n--> c";
    script(source);
    let options = ParseOptions {
        allow_html_comments: false,
        ..ParseOptions::default()
    };
    fails(source, &options);
}

// -- eval and the Function constructor --------------------------------------

#[test]
fn eval_contexts() {
    let none = ParseOptions::default();
    let mut names = Names::new();
    let x = names.intern("x");
    for source in ["new.target", "super.a", "super()", "this.#x"] {
        fails(source, &none);
    }
    let all = ParseOptions {
        eval: Some(EvalContext {
            in_function: true,
            in_method: true,
            in_derived_constructor: true,
            in_class_field_init: false,
            private_names: vec![x],
        }),
        ..ParseOptions::default()
    };
    for source in [
        "new.target",
        "super.a",
        "super()",
        "this.#x",
        "class A { y = this.#x }",
    ] {
        assert!(parse(source, &mut names, &all).is_ok(), "{source}");
    }
    assert!(parse("this.#other", &mut names, &all).is_err());
    assert!(parse("arguments", &mut names, &all).is_ok());
    let field = ParseOptions {
        eval: Some(EvalContext {
            in_class_field_init: true,
            ..EvalContext::default()
        }),
        ..ParseOptions::default()
    };
    assert!(parse("() => arguments", &mut names, &field).is_err());
    assert!(parse("function f() { arguments }", &mut names, &field).is_ok());
}

#[test]
fn function_constructor() {
    let make = |params, body, is_async, is_generator| {
        let options = ParseOptions::default();
        parse_function(
            params,
            body,
            is_async,
            is_generator,
            &mut Names::new(),
            &options,
        )
    };
    let made = make("a, b", "return a", true, true).unwrap();
    let source = String::from_utf8(made.source).unwrap();
    assert_eq!(source, "async function* anonymous(a, b\n) {\nreturn a\n}");
    assert_eq!(made.function.span, Span::new(0, source.len() as u32));
    assert_eq!(made.function.params.length, 2);
    assert!(made.function.is_async && made.function.is_generator);
    assert_eq!(make("", "/a/g", false, false).unwrap().regexps.len(), 1);

    assert!(make("/*", "*/) {", false, false).is_err());
    assert!(make("a) { }, function (b", "", false, false).is_err());
    assert!(make("", "}, function () {", false, false).is_err());
    assert!(make("a = 1", "'use strict'", false, false).is_err());
    assert!(make("a, a", "'use strict'", false, false).is_err());
    assert!(make("a = await 1", "", true, false).is_err());
    assert!(make("", "super.x", false, false).is_err());
    assert!(make("", "#!x", false, false).is_err());
    assert!(make("a //", "// b", false, false).is_ok());
    assert!(make("\n-->", "\n-->", false, false).is_ok());
    assert!(make("a, a", "new.target; yield", false, false).is_ok());
}

// -- modules ----------------------------------------------------------------

#[test]
fn module_tables() {
    let mut names = Names::new();
    let source = "import a, { b as c } from 'm';
        import * as ns from 'm';
        import defer * as d from 'm';
        import source s from 'm';
        import 'n' with { type: 'json' };
        export { c, ns, x as 'y z' };
        export * from 'n';
        export * as all from 'm';
        export default function () {}
        export let x;";
    let options = options(false, SourceKind::Module);
    let program = parse(source, &mut names, &options).unwrap();
    let module = &program.module;
    let phases: Vec<_> = module.requests.iter().map(|r| r.phase).collect();
    use ImportPhase::*;
    assert_eq!(phases, [Evaluation, Defer, Source, Evaluation, Evaluation]);
    assert_eq!(module.requests[3].attributes.len(), 1);
    let imports: Vec<_> = module
        .imports
        .iter()
        .map(|i| (i.request, i.import))
        .collect();
    let b = names.intern("b");
    assert_eq!(
        imports,
        [
            (0, ImportName::Named(known::default)),
            (0, ImportName::Named(b)),
            (0, ImportName::Namespace),
            (1, ImportName::Namespace),
            (2, ImportName::Source),
        ]
    );
    assert_eq!(module.star_exports, [4]);
    let indirect: Vec<_> = module.indirect_exports.iter().map(|e| e.import).collect();
    assert_eq!(
        indirect,
        [
            ImportName::Named(b),
            ImportName::Namespace,
            ImportName::Namespace
        ]
    );
    let local: Vec<_> = module
        .local_exports
        .iter()
        .map(|e| names.display(e.exported))
        .collect();
    assert_eq!(local, ["y z", "default", "x"]);
    assert_eq!(module.local_exports[1].local, known::star_default);
}

#[test]
fn top_level_await() {
    let has = |source| {
        let options = options(false, SourceKind::Module);
        let program = parse(source, &mut Names::new(), &options).unwrap();
        program.has_top_level_await
    };
    assert!(has("await 1"));
    assert!(has("for await (a of b);"));
    assert!(has("{ await using a = b }"));
    assert!(has("class A { [await 1] }"));
    assert!(!has("async () => await 1"));
    assert!(!has("async function f() { for await (a of b); }"));
}

// -- TypeScript -------------------------------------------------------------

/// The TypeScript and its hand-erased form must give the same tree, spans
/// aside. Names are shared, so equal indexes mean equal text.
fn erases_to(ts: &str, js: &str) {
    let mut names = Names::new();
    let typed = parse(ts, &mut names, &options(true, SourceKind::Module))
        .unwrap_or_else(|e| panic!("{ts}: {e}"));
    let plain = parse(js, &mut names, &options(false, SourceKind::Module))
        .unwrap_or_else(|e| panic!("{js}: {e}"));
    let show = |program: &Program| {
        let text = format!("{:?}", (&program.body, &program.module, program.flags));
        let mut out = String::new();
        for (i, part) in text.split("Span {").enumerate() {
            out.push_str(if i == 0 {
                part
            } else {
                part.split_once('}').unwrap().1
            });
        }
        let empty = "Stmt { kind: Empty, span:  }";
        out.replace(&format!("{empty}, "), "")
            .replace(&format!(", {empty}"), "")
            .replace(empty, "")
    };
    assert_eq!(show(&typed), show(&plain), "{ts}");
}

#[test]
fn typescript_erases() {
    for (ts, js) in [
        ("let a: number = 1, b!: string;", "let a = 1, b;"),
        (
            "type A<T> = T extends (infer U extends string)[] ? U : never",
            "",
        ),
        (
            "type A = { -readonly [K in keyof T as `x${K}`]+?: T[K] }",
            "",
        ),
        ("type A = [a: string, b?: number, ...rest: c[]]", ""),
        (
            "type A = abstract new <T>(x: T, ...y: any[]) => asserts x is T",
            "",
        ),
        (
            "type A = typeof import('m') | import('m').B<C> | unique symbol | -1",
            "",
        ),
        (
            "type A = { get x(): number; set x(v); new (): A; (): B; [k: string]: any; m?<T>(): T }",
            "",
        ),
        (
            "type A = X extends <T>() => T extends B ? 1 : 2 ? true : false",
            "",
        ),
        ("type A = B\n[c]", "[c]"),
        ("type\nA = 1", "type\nA = 1"),
        ("interface A<T> extends B<T>, C.D { x: T }\nf()", "f()"),
        (
            "function f(this: Window, a?: number, ...b: any[]): a is string {}",
            "function f(a, ...b) {}",
        ),
        (
            "function f(a: string): void; function f(a: any) {}",
            "function f(a) {}",
        ),
        (
            "f<T>(x); new A<B<C>>(y); g<T>`z`; a?.<T>(b); h<T>;",
            "f(x); new A(y); g`z`; a?.(b); h;",
        ),
        ("a < b > c; a < b || c > (d)", "a < b > c; a < b || c > (d)"),
        ("f(a < b, c > d); f(a<b, c>(d))", "f(a < b, c > d); f(a(d))"),
        ("a << b; f<<T>(x: T) => void>(g)", "a << b; f(g)"),
        (
            "x as any as T; y satisfies U; z!.w![0]!()",
            "x; y; z.w[0]()",
        ),
        (
            "(x as any) = 1; a! += 1; (<T>(x: T) => x)",
            "(x) = 1; a += 1; ((x) => x)",
        ),
        ("let x = y as any\n(z)", "let x = y;\n(z)"),
        ("a = b!\n++c", "a = b\n++c"),
        ("a + b as T == c", "a + b == c"),
        (
            "(a: number, { b }: C, [d]?: E, f: G = 1): H => a",
            "(a, { b }, [d], f = 1) => a",
        ),
        (
            "async <T,>(a: T): Promise<T> => a; async<T>(b)",
            "async (a) => a; async(b)",
        ),
        ("a ? (b) : c => d", "a ? (b) : c => d"),
        ("a ? (b): c => d : e", "a ? (b) => d : e"),
        ("a ? (b, c) : (d): e => f", "a ? (b, c) : (d) => f"),
        ("a ? (b) => (c) : d => e", "a ? (b) => (c) : d => e"),
        ("switch (a) { case (b): c }", "switch (a) { case (b): c }"),
        (
            "abstract class A<T> extends B<T> implements C, D { private readonly x?: T = 1; \
             declare y: T; abstract z: T; [k: string]: T; static override m<U>(this: A): U {} \
             abstract n(): void; constructor(); constructor(a?: T) { super() } w!: T; accessor v: T }",
            "class A extends B { x = 1; static m() {} constructor(a) { super() } w; accessor v }",
        ),
        ("class A { private\nx }", "class A { private\nx }"),
        (
            "class A { readonly; declare; abstract() {} }",
            "class A { readonly; declare; abstract() {} }",
        ),
        (
            "declare const a: number; declare function f(): void; declare enum E { A }",
            "",
        ),
        (
            "declare module 'm' { export const x: number; export default x } let x",
            "let x",
        ),
        (
            "declare global { interface Window {} } namespace N { export type T = 1 }",
            "",
        ),
        (
            "import type { A } from 'a'; import type B from 'b'; import type * as C from 'c'",
            "",
        ),
        (
            "import { type A, type B as C, type as D } from 'm'",
            "import { type as D } from 'm'",
        ),
        (
            "import type from 'm'; export type { type }; export type * from 'n'",
            "import type from 'm'",
        ),
        (
            "let A; export { type B, A }; export declare const z: number",
            "let A; export { A }",
        ),
        ("export default interface A {}", ""),
        ("try {} catch (e: unknown) {}", "try {} catch (e) {}"),
        ("for (const a of b as T[]) ;", "for (const a of b) ;"),
        (
            "({ m<T>(a: T): T { return a }, get x(): number { return 1 } })",
            "({ m(a) { return a }, get x() { return 1 } })",
        ),
        ("if (a) type\n= 1", "if (a) type\n= 1"),
        (
            "let as = 1, satisfies = as; type = as",
            "let as = 1, satisfies = as; type = as",
        ),
    ] {
        erases_to(ts, js);
    }
}

#[test]
fn typescript_with_meaning_is_unsupported() {
    let ts = options(true, SourceKind::Module);
    for (source, message) in [
        (
            "enum A { B }",
            "TypeScript enum is not supported in strip-only mode",
        ),
        (
            "export const enum A { B }",
            "TypeScript enum is not supported in strip-only mode",
        ),
        (
            "class A { constructor(private a) {} }",
            "TypeScript parameter property is not supported in strip-only mode",
        ),
        (
            "namespace A { export let x = 1 }",
            "TypeScript namespace declaration is not supported in strip-only mode",
        ),
        (
            "import x = require('m')",
            "TypeScript import equals declaration is not supported in strip-only mode",
        ),
        (
            "export = 1",
            "TypeScript export assignment is not supported in strip-only mode",
        ),
        (
            "module A {}",
            "`module` keyword is not supported. Use `namespace` instead.",
        ),
    ] {
        let error = fails(source, &ts);
        assert_eq!(error.kind, ErrorKind::UnsupportedTypeScript, "{source}");
        assert_eq!(error.message, message);
    }
    let error = fails("@d export function f() {}", &ts);
    assert_eq!(error.kind, ErrorKind::Syntax);
    fails("let a: number", &options(false, SourceKind::Module));
}

#[test]
fn transform_types() {
    let options = ParseOptions {
        transform_types: true,
        ..options(true, SourceKind::Module)
    };
    let mut names = Names::new();
    let source = "export enum A { B, 'c' = 1 } enum A { D }
        class C extends E { constructor(private a: X, public readonly b = 1) { 'x'; super(); f() } }";
    let program = parse(source, &mut names, &options).unwrap();
    let StmtKind::TsEnum(e) = &program.body[0].kind else {
        panic!()
    };
    assert_eq!((e.members.len(), e.is_const), (2, false));
    assert_eq!(program.module.local_exports.len(), 1);
    let StmtKind::Class(class) = &program.body[2].kind else {
        panic!()
    };
    let constructor = class.constructor.as_ref().unwrap();
    assert!(constructor.flags.uses_this);
    assert_eq!(constructor.params.length, 1);
    // 'x'; super(); this.a = a; this.b = b; f()
    let kinds: Vec<_> = constructor
        .body
        .iter()
        .map(|s| match &s.kind {
            StmtKind::Expr(e) => match e.kind {
                ExprKind::Assign { .. } => "assign",
                ExprKind::SuperCall(_) => "super",
                ExprKind::Call { .. } => "call",
                _ => "other",
            },
            _ => "statement",
        })
        .collect();
    assert_eq!(kinds, ["other", "super", "assign", "assign", "call"]);
}
