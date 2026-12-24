//! `await` at the top level of a script, for REPLs.
//!
//! The script becomes the body of an async function. So that its declarations
//! outlive the call, `var`, `let` and `const` turn into assignments to
//! variables declared outside, as in Node's REPL. What follows moves by no
//! line, so error positions stay right to the line.

use opon_syntax::ast::{
    Pattern, PatternKind, Program, SourceKind, Stmt, StmtKind, VarDecl, VarKind,
};
use opon_syntax::names::{Name, Names};
use opon_syntax::{ParseOptions, parse_wtf8};
use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;
use opon_vm::{Result, Runtime, Value};
use std::rc::Rc;

/// Edits of a text: ranges and what takes their place.
type Edits = Vec<(usize, usize, String)>;

/// Whether the script needs the treatment: it is an error as a script, but not
/// as a module, and awaits something at its top level.
pub fn needs_rewrite(text: &[u8], options: &ScriptOptions) -> bool {
    let memmem = |needle: &[u8]| text.windows(needle.len()).any(|w| w == needle);
    memmem(b"await")
        && parse(text, SourceKind::Script, options).is_none()
        && rewrite(text, options).is_some()
}

fn parse(text: &[u8], kind: SourceKind, options: &ScriptOptions) -> Option<(Program, Names)> {
    let mut names = Names::new();
    let options = ParseOptions {
        kind,
        typescript: options.typescript,
        transform_types: options.transform_types,
        ..ParseOptions::default()
    };
    parse_wtf8(text, &mut names, &options)
        .ok()
        .map(|program| (program, names))
}

/// The script as one expression whose value is a promise for
/// `{ value: completion }`. `None` if it has a syntax error, or no top-level
/// `await`.
pub fn rewrite(text: &[u8], options: &ScriptOptions) -> Option<Vec<u8>> {
    // As the body of an async function: like a module, but not strict, and
    // without imports.
    const PREFIX: &[u8] = b"(async () => {";
    let wrapped = [PREFIX, text, b"\n})()"].concat();
    let (program, names) = parse(&wrapped, SourceKind::Script, options)?;
    let body = function_body(&program)?;
    let mut declared = Vec::new();
    let mut functions = Vec::new();
    let mut edits = Edits::new();
    let count = body.len();
    for (i, statement) in body.iter().enumerate() {
        let span = (statement.span.start as usize, statement.span.end as usize);
        match &statement.kind {
            StmtKind::Var(decl) if !matches!(decl.kind, VarKind::Using | VarKind::AwaitUsing) => {
                hoist(decl, span, &wrapped, &names, &mut declared, &mut edits);
            }
            StmtKind::Function(f) => {
                if let Some(name) = f.name {
                    let name = text_of(&names, name);
                    edits.push((span.1, span.1, format!(" globalThis.{name} = {name};")));
                    functions.push(name);
                }
            }
            StmtKind::Class(class) => {
                if let Some(name) = class.name {
                    let name = text_of(&names, name);
                    edits.push((span.0, span.0, format!("{name} = ")));
                    declared.push(name);
                }
            }
            StmtKind::Expr(e) if i + 1 == count => {
                edits.push((span.0, span.0, "return { value: (".into()));
                edits.push((e.span.end as usize, span.1, ") };".into()));
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if !declared.is_empty() {
        declared.sort();
        declared.dedup();
        out.extend_from_slice(format!("var {}; ", declared.join(", ")).as_bytes());
    }
    edits.sort_by_key(|e| (e.0, e.1));
    let mut at = 0;
    for (start, end, new) in edits {
        out.extend_from_slice(&wrapped[at..start]);
        out.extend_from_slice(new.as_bytes());
        at = end;
    }
    // Without a value at the end.
    out.extend_from_slice(&wrapped[at..wrapped.len() - 4]);
    out.extend_from_slice(b"return { value: undefined }; })()");
    Some(out)
}

fn function_body(program: &Program) -> Option<&[Stmt]> {
    use opon_syntax::ast::ExprKind;
    let [
        Stmt {
            kind: StmtKind::Expr(e),
            ..
        },
    ] = &program.body[..]
    else {
        return None;
    };
    let ExprKind::Call { callee, .. } = &e.kind else {
        return None;
    };
    let mut callee = &**callee;
    while let ExprKind::Paren(inner) = &callee.kind {
        callee = inner;
    }
    let ExprKind::Function(f) = &callee.kind else {
        return None;
    };
    Some(&f.body)
}

fn text_of(names: &Names, name: Name) -> String {
    String::from_utf8_lossy(names.wtf8(name)).into_owned()
}

/// `let [a] = x, b;` becomes `void ([a] = x, b = undefined);`
fn hoist(
    decl: &VarDecl,
    (start, end): (usize, usize),
    text: &[u8],
    names: &Names,
    declared: &mut Vec<String>,
    edits: &mut Edits,
) {
    let Some(first) = decl.decls.first() else {
        return;
    };
    edits.push((start, first.span.start as usize, "void (".into()));
    for declarator in &decl.decls {
        bound_names(&declarator.target, names, declared);
        if let Some(init) = &declarator.init {
            // A type between the two has no place in an assignment.
            let (from, to) = (
                declarator.target.span.end as usize,
                init.span.start as usize,
            );
            if let Some(sign) = text[from..to].iter().rposition(|&b| b == b'=')
                && text[from..from + sign].contains(&b':')
            {
                edits.push((from, from + sign, " ".into()));
            }
        } else {
            let at = declarator.span.end as usize;
            let new = if decl.kind == VarKind::Var {
                ""
            } else {
                " = undefined"
            };
            edits.push((at, at, new.into()));
        }
    }
    let last = decl.decls.last().expect("there is a first").span.end as usize;
    let semicolon = text[last..end].contains(&b';');
    edits.push((last, last, ")".into()));
    if !semicolon {
        edits.push((end, end, ";".into()));
    }
}

fn bound_names(pattern: &Pattern, names: &Names, out: &mut Vec<String>) {
    match &pattern.kind {
        PatternKind::Ident(name) => out.push(text_of(names, *name)),
        PatternKind::Expr(_) => {}
        PatternKind::Array { elements, rest } => {
            elements
                .iter()
                .flatten()
                .for_each(|e| bound_names(&e.target, names, out));
            rest.iter().for_each(|p| bound_names(p, names, out));
        }
        PatternKind::Object { props, rest } => {
            props
                .iter()
                .for_each(|p| bound_names(&p.value.target, names, out));
            rest.iter().for_each(|p| bound_names(p, names, out));
        }
    }
}

/// Runs a script that may use `await`. Returns a promise for `{ value }`.
pub fn eval_async(rt: &mut Runtime, source: &Rc<Source>, options: &ScriptOptions) -> Result {
    if needs_rewrite(&source.text, options)
        && let Some(text) = rewrite(&source.text, options)
    {
        let source = Source::new(source.name.clone(), text);
        return rt.eval_script(&source, options);
    }
    let result = rt.eval_script(source, options);
    let promise = rt.new_promise();
    match rt.catch(result)? {
        Ok(value) => {
            let result = rt.new_object();
            rt.define_builtin(result, "value", value, opon_vm::shape::attr::ALL);
            rt.resolve_promise(promise, result.into());
        }
        Err(error) => rt.reject_promise(promise, error),
    }
    Ok(Value::from(promise))
}
