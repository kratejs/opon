//! `opon`: what the library needs of the engine that Node has elsewhere.

use crate::compile::text_of;
use crate::support::{Binding, bool_arg, methods, set, set_string, string_arg};
use opon_syntax::ast::SourceKind;
use opon_syntax::{ErrorKind, ParseOptions, Stripped, SyntaxError, line_column, strip_types};
use opon_vm::{Args, Result, Runtime, Value};

pub static BINDING: Binding = Binding {
    name: "opon",
    init: |rt, target| {
        methods(rt, target, &[("transformTypeScript", transform)]);
        Ok(())
    },
};

/// (source, transform, filename, sourceMap): `{ code, map }`, or throws what
/// SWC does: an object that tells an error in the syntax from syntax it does
/// not support.
fn transform(rt: &mut Runtime, args: &Args) -> Result {
    let Some(source) = args.get(0).as_string() else {
        return rt.throw_type("source must be a string");
    };
    let transforms = bool_arg(args, 1);
    let filename = string_arg(rt, args, 2)?;
    let source = String::from_utf8_lossy(&text_of(source)).into_owned();
    let result = match strip(&source, SourceKind::Module, transforms) {
        // Some CommonJS is no module.
        Err(first) => strip(&source, SourceKind::Script, transforms).map_err(|_| first),
        stripped => stripped,
    };
    let object = rt.new_object();
    match result {
        Ok(Stripped { code, mappings }) => {
            set_string(rt, object, "code", &code);
            if bool_arg(args, 3) {
                let map = rt.new_object();
                set(rt, map, "version", Value::int(3));
                let name = rt.string_value(&filename);
                let sources = rt.new_array_from(&[name]);
                set(rt, map, "sources", sources.into());
                let names = rt.new_array();
                set(rt, map, "names", names.into());
                set_string(rt, map, "mappings", &mappings);
                let map = rt.stringify_json(map.into(), Value::UNDEFINED, Value::UNDEFINED)?;
                set(rt, object, "map", map);
            }
            Ok(object.into())
        }
        Err(error) => {
            let is_unsupported = error.kind == ErrorKind::UnsupportedTypeScript;
            let code = if is_unsupported {
                "UnsupportedSyntax"
            } else {
                "InvalidSyntax"
            };
            set_string(rt, object, "code", code);
            set_string(rt, object, "message", &error.message);
            set_string(rt, object, "filename", &filename);
            let line = line_column(source.as_bytes(), error.span.start).line;
            set(rt, object, "startLine", Value::from(line));
            let snippet = snippet(&source, error.span.start, error.span.end);
            set_string(rt, object, "snippet", &snippet);
            rt.throw(object.into())
        }
    }
}

/// The lines of an error with one line around them, as SWC shows them.
fn snippet(source: &str, start: u32, end: u32) -> String {
    let [from, to] = [start, end.max(start)].map(|at| line_column(source.as_bytes(), at));
    let lines: Vec<&str> = source.lines().collect();
    let line = |number: u32| lines.get((number as usize).wrapping_sub(1)).copied();
    let mut out = String::new();
    for number in from.line.saturating_sub(1)..=to.line + 1 {
        let Some(text) = line(number) else { continue };
        if from.line != to.line {
            out.push_str(if number == from.line || number == to.line {
                "  > "
            } else {
                "    "
            });
        }
        out.push_str(text);
        out.push('\n');
        if from.line == to.line && number == from.line {
            let width = to.column.saturating_sub(from.column).max(1) as usize;
            out.push_str(&" ".repeat((from.column as usize).saturating_sub(1)));
            out.push_str(&"^".repeat(width));
            out.push('\n');
        }
    }
    out
}

fn strip(
    source: &str,
    kind: SourceKind,
    transform_types: bool,
) -> std::result::Result<Stripped, SyntaxError> {
    let options = ParseOptions {
        kind,
        transform_types,
        ..ParseOptions::default()
    };
    if !source.starts_with("#!") {
        return strip_types(source, &options);
    }
    // Such a line counts only at the start; as a comment it goes anywhere.
    let mut stripped = strip_types(&source.replacen("#!", "//", 1), &options)?;
    // Parameter properties and the like come after it.
    if let Some(rest) = stripped.code.strip_prefix("//") {
        stripped.code = format!("#!{rest}");
    }
    Ok(stripped)
}
