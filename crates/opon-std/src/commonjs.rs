//! CommonJS: `require`, and importing such files from modules.

use crate::host::host;
use crate::module_loader::{
    self, FileLoader, Format, REQUIRE_CONDITIONS, current, key_of, normalize, options_for,
    throw_code, throw_missing_package, to_source,
};
use opon_syntax::ast::{ExprKind, SourceKind, Stmt, StmtKind};
use opon_syntax::names::Names;
use opon_syntax::{ParseOptions, SyntaxError, parse_wtf8};
use opon_vm::code::Source;
use opon_vm::error::ErrorKind;
use opon_vm::eval::ScriptOptions;
use opon_vm::heap::Marker;
use opon_vm::module::Module;
use opon_vm::object::Object;
use opon_vm::promise::{PromiseData, PromiseState};
use opon_vm::shape::attr;
use opon_vm::{Args, Result, Runtime, Value};
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub struct State {
    /// `require.cache`: module objects by path. Undefined until it is needed.
    cache: Value,
    /// `require.main`
    main: Value,
}
impl Default for State {
    fn default() -> State {
        State {
            cache: Value::UNDEFINED,
            main: Value::UNDEFINED,
        }
    }
}
impl State {
    pub fn trace(&self, marker: &mut Marker) {
        marker.values(&[self.cache, self.main]);
    }
}

fn cache(rt: &mut Runtime) -> Object {
    if let Some(cache) = host(rt).commonjs.cache.as_object() {
        return cache;
    }
    let cache = rt.new_object_with_proto(None);
    host(rt).commonjs.cache = cache.into();
    cache
}

// --- Compiling --------------------------------------------------------------------

/// The function around a file. It stays on the first line, where positions
/// leave it out.
const HEAD: &str = "(function (exports, require, module, __filename, __dirname) {";
const TAIL: &str = "\n})";

fn wrap(text: &[u8]) -> Vec<u8> {
    // A `#!` line counts only at the very start; as a comment it goes anywhere.
    let (start, rest) = match text.strip_prefix(b"#!") {
        Some(rest) => (&b"//"[..], rest),
        None => (&b""[..], text),
    };
    [HEAD.as_bytes(), start, rest, TAIL.as_bytes()].concat()
}

/// Whether text can be the body of that function.
pub fn check_syntax(text: &[u8], options: &ScriptOptions) -> std::result::Result<(), SyntaxError> {
    let text = wrap(text);
    let options = ParseOptions {
        kind: SourceKind::Script,
        typescript: options.typescript,
        transform_types: options.transform_types,
        ..ParseOptions::default()
    };
    let program = parse_wtf8(&text, &mut Names::new(), &options)?;
    // It might end the function early and go on after it.
    let is_one_function = match &program.body[..] {
        [
            Stmt {
                kind: StmtKind::Expr(e),
                ..
            },
        ] => {
            let mut e = e;
            while let ExprKind::Paren(inner) = &e.kind {
                e = inner;
            }
            matches!(&e.kind, ExprKind::Function(f) if f.span.end as usize == text.len() - 1)
        }
        _ => false,
    };
    if is_one_function {
        return Ok(());
    }
    Err(SyntaxError {
        message: "Unexpected token '}'".into(),
        span: program.span,
        kind: opon_syntax::ErrorKind::Syntax,
    })
}

fn compile(rt: &mut Runtime, path: &str, text: &[u8]) -> Result {
    let options = options_for(rt, path);
    let source = Source::with_prefix(path, wrap(text), HEAD.len() as u32);
    let code = rt.compile_script(&source, &options)?;
    // As in `check_syntax`: the text may not end the function early.
    let unit = &code.unit.unit;
    let is_one_function = match unit.functions[0].functions[..] {
        [only] => unit.functions[only as usize].source.1 as usize == source.text.len() - 1,
        _ => false,
    };
    if !is_one_function {
        return rt.throw_syntax("Unexpected token '}'");
    }
    rt.run_code(code, Value::NULL, rt.realm.global_this)
}

// --- Loading ----------------------------------------------------------------------

/// A new module object, already in the cache.
fn new_module(rt: &mut Runtime, path: &str, parent: Value) -> Result<Object> {
    let module = rt.new_object();
    let filename = rt.string_value(path);
    let is_main = host(rt).commonjs.main.is_undefined();
    let id = if is_main {
        rt.string_value(".")
    } else {
        filename
    };
    let directory = Path::new(path).parent().unwrap_or(Path::new("/"));
    let directory = rt.string_value(&directory.to_string_lossy());
    let exports = rt.new_object();
    let children = rt.new_array();
    let mut paths = opon_vm::List::new(rt);
    for path in module_loader::node_modules(Path::new(path)) {
        let path = rt.string_value(&path.to_string_lossy());
        paths.push(rt, path);
    }
    let paths = paths.into_array(rt);
    for (name, value) in [
        ("id", id),
        ("path", directory),
        ("exports", exports.into()),
        ("filename", filename),
        ("loaded", false.into()),
        ("children", children.into()),
        ("paths", paths.into()),
    ] {
        rt.define_builtin(module, name, value, attr::ALL);
    }
    rt.define_builtin(module, "parent", parent, attr::HIDDEN);
    if let Some(parent) = parent.as_object()
        && let Some(siblings) = rt.get_str(parent, "children")?.as_object()
        && siblings.is_array_kind()
    {
        rt.push_element(siblings, module.into());
        siblings.set_array_length(siblings.elements().len() as u32);
    }
    if is_main {
        host(rt).commonjs.main = module.into();
    }
    let require = new_require(rt, path, module.into());
    rt.define_builtin(module, "require", require.into(), attr::HIDDEN);
    let (cache, key) = (cache(rt), rt.key(path));
    rt.put_own(cache, key, module.into(), attr::ALL);
    Ok(module)
}

/// Runs a file and returns its module object.
fn run(rt: &mut Runtime, path: &str, text: &[u8], parent: Value) -> Result<Object> {
    let module = new_module(rt, path, parent)?;
    let result = run_body(rt, module, path, text);
    if result.is_err() {
        // The next `require` tries again.
        let (cache, key) = (cache(rt), rt.key(path));
        if !rt.is_uncatchable() {
            let error = rt.take_exception();
            rt.delete_property(cache, key)?;
            rt.throw::<()>(error)?;
        }
    }
    result.map(|()| module)
}

fn run_body(rt: &mut Runtime, module: Object, path: &str, text: &[u8]) -> Result<()> {
    let function = compile(rt, path, text)?;
    call(rt, module, path, function)
}

/// Calls the function around a file.
fn call(rt: &mut Runtime, module: Object, path: &str, function: Value) -> Result<()> {
    let exports = rt.get_str(module, "exports")?;
    let require = rt.get_str(module, "require")?;
    let filename = rt.string_value(path);
    let directory = rt.get_str(module, "path")?;
    rt.call(
        function,
        exports,
        &[exports, require, module.into(), filename, directory],
    )?;
    rt.set_str(module, "loaded", true.into())
}

/// Runs the program's main file. With `or_module`, returns false without
/// running anything if it turns out to be a module.
pub fn run_main(rt: &mut Runtime, path: &str, text: &[u8], or_module: bool) -> Result<bool> {
    let function = match compile(rt, path, text) {
        Ok(function) => function,
        Err(throw) => {
            if or_module && module_loader::is_module(text, &options_for(rt, path)) {
                rt.take_exception();
                return Ok(false);
            }
            return Err(throw);
        }
    };
    let module = new_module(rt, path, Value::NULL)?;
    call(rt, module, path, function)?;
    Ok(true)
}

fn read(rt: &mut Runtime, path: &str) -> Result<Vec<u8>> {
    match std::fs::read(path) {
        Ok(text) => Ok(text),
        Err(error) => rt.throw_type(&format!("Cannot load module '{path}': {error}")),
    }
}

fn parse_json(rt: &mut Runtime, path: &str, text: Vec<u8>) -> Result {
    let text = String::from_utf8(to_source(text)).expect("made valid");
    let text = rt.new_string(&text);
    let result = rt.parse_json(text);
    if result.is_err() && !rt.is_uncatchable() {
        let error = rt.take_exception();
        if let Some(o) = error.as_object() {
            let message = rt.get_str(o, "message")?;
            let message = format!("{path}: {}", rt.to_string(message)?.to_rust_string());
            let message = rt.string_value(&message);
            rt.set_str(o, "message", message)?;
        }
        return rt.throw(error);
    }
    result
}

/// `module.exports` of a file, which runs if it has not.
fn load_file(rt: &mut Runtime, path: &str, parent: Value) -> Result {
    let (cache, key) = (cache(rt), rt.key(path));
    if let Some(module) = rt.get(cache, key)?.as_object() {
        return rt.get_str(module, "exports");
    }
    module_loader::check_types_allowed(rt, path)?;
    if path.ends_with(".node") {
        return rt.throw_type(&format!(
            "Cannot load '{path}': native addons are not supported"
        ));
    }
    let loader = current(rt);
    let format = loader.format_of(rt, path)?;
    let text = read(rt, path)?;
    if format == Format::Json {
        let value = parse_json(rt, path, text)?;
        let module = new_module(rt, path, parent)?;
        rt.set_str(module, "exports", value)?;
        rt.set_str(module, "loaded", true.into())?;
        return Ok(value);
    }
    let text = to_source(text);
    let options = options_for(rt, path);
    if format == Format::Module
        || format == Format::Detect && module_loader::is_module(&text, &options)
    {
        let exports = require_module(rt, path)?;
        let module = new_module(rt, path, parent)?;
        rt.set_str(module, "exports", exports)?;
        rt.set_str(module, "loaded", true.into())?;
        return Ok(exports);
    }
    let module = run(rt, path, &text, parent)?;
    rt.get_str(module, "exports")
}

/// `require` of a module: its namespace, if it can be run without waiting.
fn require_module(rt: &mut Runtime, path: &str) -> Result {
    let promise = rt.import_now(path)?;
    let Some((module, promise)) = promise else {
        let message = format!("require() cannot load the module {path}: it is still being loaded");
        return throw_code(rt, ErrorKind::Error, "ERR_REQUIRE_CYCLE_MODULE", &message);
    };
    let data = promise.data::<PromiseData>().expect("a promise");
    rt.promise_handled(promise);
    match data.state {
        PromiseState::Fulfilled => {}
        PromiseState::Rejected => return rt.throw(data.value),
        PromiseState::Pending => {
            let message = "require() cannot be used on an ESM graph with top-level await. Use import() instead.";
            return throw_code(rt, ErrorKind::Error, "ERR_REQUIRE_ASYNC_MODULE", message);
        }
    }
    let namespace = rt.module_namespace(module)?;
    let key = rt.key("module.exports");
    if rt.has_own_property(namespace, key)? {
        return rt.get(namespace, key);
    }
    Ok(namespace.into())
}

// --- Resolving --------------------------------------------------------------------

/// `LOAD_AS_FILE` and `LOAD_AS_DIRECTORY`
fn find_file(
    loader: &FileLoader,
    rt: &mut Runtime,
    path: &Path,
    is_directory: bool,
) -> Result<Option<PathBuf>> {
    if !is_directory {
        for suffix in ["", ".js", ".json", ".node"] {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            let candidate = PathBuf::from(name);
            if candidate.is_file() {
                return Ok(Some(candidate));
            }
        }
    }
    if !path.is_dir() {
        return Ok(None);
    }
    let package = loader.package_in(rt, path)?;
    let main = package
        .as_deref()
        .and_then(|p| p.text("main"))
        .unwrap_or("");
    Ok(module_loader::main_file(path, main))
}

/// The file or built-in module that `require(specifier)` in `referrer` means.
fn resolve(rt: &mut Runtime, specifier: &str, referrer: &str) -> Result<String> {
    if let Some(key) = crate::modules::builtin_key(specifier) {
        return Ok(key.to_string());
    }
    let loader = current(rt);
    let referrer_path = Path::new(referrer);
    let is_relative = specifier.starts_with("./")
        || specifier.starts_with("../")
        || matches!(specifier, "." | "..");
    let found = if is_relative || specifier.starts_with('/') {
        let base = referrer_path.parent().unwrap_or(Path::new("/"));
        let is_directory = specifier.ends_with('/')
            || specifier.ends_with('.')
                && is_relative
                && matches!(specifier.rsplit('/').next(), Some("." | ".."));
        find_file(&loader, rt, &normalize(&base.join(specifier)), is_directory)?
    } else {
        match loader.resolve_package(rt, specifier, referrer_path, &REQUIRE_CONDITIONS)? {
            Some(path) => find_file(&loader, rt, &path, false)?,
            None if module_loader::is_node_builtin(specifier) => {
                return throw_missing_package(rt, specifier, Some(referrer));
            }
            None => None,
        }
    };
    if let Some(path) = found.and_then(|p| p.canonicalize().ok()) {
        return Ok(path.to_string_lossy().into_owned());
    }
    let message = format!("Cannot find module '{specifier}'\nRequire stack:\n- {referrer}");
    throw_code(rt, ErrorKind::Error, "MODULE_NOT_FOUND", &message)
}

/// Defines `require` and `module` as global variables, for code that is in no
/// file.
pub fn define_globals(rt: &mut Runtime) {
    rt.enter(|rt| {
        let global = rt.realm.global;
        rt.define_lazy(global, "require", attr::HIDDEN, |rt| {
            new_require(rt, &key_of("[eval]"), Value::UNDEFINED).into()
        });
        rt.define_lazy(global, "module", attr::HIDDEN, |rt| {
            let module = new_module(rt, &key_of("[eval]"), Value::UNDEFINED);
            module.map_or(Value::UNDEFINED, Value::from)
        });
    });
}

/// The `require` function of a file.
pub fn new_require(rt: &mut Runtime, filename: &str, module: Value) -> Object {
    let filename = rt.string_value(filename);
    let require = rt.new_native_closure(require, 1, [filename, module]);
    let name = rt.key("require");
    rt.set_function_name(require, name, None);
    let resolve = rt.new_native_closure(require_resolve, 1, [filename, module]);
    rt.set_function_name(resolve, rt.names.resolve, None);
    let cache = cache(rt);
    let main = host(rt).commonjs.main;
    for (name, value) in [
        ("resolve", resolve.into()),
        ("main", main),
        ("cache", cache.into()),
    ] {
        rt.define_builtin(require, name, value, attr::ALL);
    }
    require
}

fn specifier_of(rt: &mut Runtime, args: &Args) -> Result<String> {
    let value = args.get(0);
    let Some(specifier) = value.as_string() else {
        let what = rt.describe(value);
        let message = format!("The \"id\" argument must be of type string. Received {what}");
        return throw_code(rt, ErrorKind::Type, "ERR_INVALID_ARG_TYPE", &message);
    };
    if specifier.is_empty() {
        let message = "The argument 'id' must be a non-empty string. Received ''";
        return throw_code(rt, ErrorKind::Type, "ERR_INVALID_ARG_VALUE", message);
    }
    Ok(specifier.to_rust_string())
}

fn require(rt: &mut Runtime, args: &Args) -> Result {
    let specifier = specifier_of(rt, args)?;
    rt.check_stack()?;
    let referrer = args.data(0).as_string().expect("a string").to_rust_string();
    let path = resolve(rt, &specifier, &referrer)?;
    if !path.starts_with('/') {
        return require_module(rt, &path);
    }
    load_file(rt, &path, args.data(1))
}

fn require_resolve(rt: &mut Runtime, args: &Args) -> Result {
    let specifier = specifier_of(rt, args)?;
    let referrer = args.data(0).as_string().expect("a string").to_rust_string();
    let mut last = None;
    if let Some(paths) = crate::host::option(rt, args.get(1), "paths")? {
        let paths = rt.iterate_to_list(paths)?;
        for &path in paths.iter() {
            let from = key_of(&format!("{}/noop.js", rt.to_string(path)?.to_rust_string()));
            let result = resolve(rt, &specifier, &from);
            match rt.catch(result)? {
                Ok(path) => return Ok(rt.string_value(&path)),
                Err(error) => last = Some(error),
            }
        }
    }
    if let Some(error) = last {
        return rt.throw(error);
    }
    let path = resolve(rt, &specifier, &referrer)?;
    Ok(rt.string_value(&path))
}

// --- Importing from modules ------------------------------------------------------------

pub fn json_module(rt: &mut Runtime, key: &str, path: &str, text: Vec<u8>) -> Result<Module> {
    let value = parse_json(rt, path, text)?;
    let module = rt.new_native_module(key, &["default"], Rc::new(|_, _| Ok(())));
    rt.set_module_export(module, "default", value)?;
    Ok(module)
}

/// A module that runs a CommonJS file. Its named exports have to be known
/// before that, so they are guessed from the text, as Node does.
pub fn import(rt: &mut Runtime, key: &str, path: &str, text: Vec<u8>) -> Result<Module> {
    let text = to_source(text);
    let options = options_for(rt, path);
    if let Err(error) = check_syntax(&text, &options) {
        let source = Source::with_prefix(path, wrap(&text), HEAD.len() as u32);
        return rt.throw_syntax_error(&error, &source);
    }
    let mut names = vec!["default".to_string(), "module.exports".to_string()];
    let mut visited = Vec::new();
    exported_names(rt, path, &text, &mut names, &mut visited);
    let list: Vec<&str> = names.iter().map(|n| &**n).collect();
    let path = path.to_string();
    let exported = names.clone();
    let evaluate = move |rt: &mut Runtime, module: Module| {
        let exports = load_file(rt, &path, Value::UNDEFINED)?;
        rt.set_module_export(module, "default", exports)?;
        rt.set_module_export(module, "module.exports", exports)?;
        let Some(o) = exports.as_object() else {
            return Ok(());
        };
        for name in &exported[2..] {
            let key = rt.key(name);
            let value = rt.get(o, key)?;
            rt.set_module_export(module, name, value)?;
        }
        Ok(())
    };
    Ok(rt.new_native_module(key, &list, Rc::new(evaluate)))
}

/// Finds `exports.x =`, `module.exports = { x }`, `defineProperty(exports, 'x'`
/// and what is passed on from other files.
fn exported_names(
    rt: &mut Runtime,
    path: &str,
    text: &[u8],
    names: &mut Vec<String>,
    visited: &mut Vec<String>,
) {
    if visited.len() > 32 || visited.iter().any(|v| v == path) {
        return;
    }
    visited.push(path.to_string());
    let mut scanner = Scanner {
        text,
        at: 0,
        names: Vec::new(),
        passed_on: Vec::new(),
    };
    scanner.run();
    for name in scanner.names {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    for specifier in scanner.passed_on {
        let Ok(target) = resolve(rt, &specifier, path) else {
            rt.catch_any();
            continue;
        };
        if target.starts_with('/')
            && !target.ends_with(".json")
            && let Ok(text) = std::fs::read(&target)
        {
            exported_names(rt, &target, &text, names, visited);
        }
    }
}

struct Scanner<'a> {
    text: &'a [u8],
    at: usize,
    names: Vec<String>,
    /// Specifiers of files whose exports this one passes on.
    passed_on: Vec<String>,
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

impl Scanner<'_> {
    fn peek(&self) -> u8 {
        self.text.get(self.at).copied().unwrap_or(0)
    }
    fn space(&mut self) {
        loop {
            while self.peek().is_ascii_whitespace() {
                self.at += 1;
            }
            let rest = &self.text[self.at.min(self.text.len())..];
            let end = if rest.starts_with(b"//") {
                rest.iter().position(|&b| b == b'\n')
            } else if rest.starts_with(b"/*") {
                rest.windows(2)
                    .skip(2)
                    .position(|w| w == b"*/")
                    .map(|n| n + 4)
            } else {
                return;
            };
            self.at = end.map_or(self.text.len(), |n| self.at + n);
        }
    }
    fn eat(&mut self, token: &str) -> bool {
        self.space();
        let found = self.text[self.at.min(self.text.len())..].starts_with(token.as_bytes());
        if found {
            self.at += token.len();
        }
        found
    }
    fn word(&mut self) -> Option<String> {
        self.space();
        let start = self.at;
        while is_word(self.peek()) {
            self.at += 1;
        }
        let word = &self.text[start..self.at];
        let is_name = word.first().is_some_and(|b| !b.is_ascii_digit());
        is_name.then(|| String::from_utf8_lossy(word).into_owned())
    }
    fn string(&mut self) -> Option<String> {
        self.space();
        let quote = self.peek();
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        let rest = &self.text[self.at + 1..];
        let end = rest
            .iter()
            .position(|&b| b == quote || b == b'\\' || b == b'\n')?;
        if rest[end] != quote {
            return None;
        }
        self.at += end + 2;
        Some(String::from_utf8_lossy(&rest[..end]).into_owned())
    }

    fn run(&mut self) {
        while self.at < self.text.len() {
            self.space();
            let b = self.peek();
            if b == b'"' || b == b'\'' {
                if self.string().is_none() {
                    self.at += 1;
                }
                continue;
            }
            if !is_word(b) {
                self.at += 1;
                continue;
            }
            let after_dot = self.at > 0 && self.text[self.at - 1] == b'.';
            let start = self.at;
            while is_word(self.peek()) {
                self.at += 1;
            }
            let word = &self.text[start..self.at];
            let after = self.at;
            match word {
                b"exports" if !after_dot => self.member(),
                b"module" if !after_dot && self.eat(".") && self.eat("exports") => {
                    if self.eat("=") && self.peek() != b'=' {
                        self.assigned();
                    } else {
                        self.member();
                    }
                }
                b"defineProperty" if self.eat("(") => {
                    if (self.eat("exports")
                        || self.eat("module") && self.eat(".") && self.eat("exports"))
                        && self.eat(",")
                    {
                        let name = self.string();
                        self.names.extend(name);
                    }
                }
                b"__exportStar" | b"__export" | b"_export_star" if self.eat("(") => self.required(),
                _ => {}
            }
            // Go over the rest again: it may hold more.
            self.at = after;
        }
    }

    /// After `exports`: `.name =` or `['name'] =`.
    fn member(&mut self) {
        let name = if self.eat(".") {
            self.word()
        } else if self.eat("[") {
            self.string().filter(|_| self.eat("]"))
        } else {
            None
        };
        if self.eat("=") && self.peek() != b'=' {
            self.names.extend(name);
        }
    }

    /// `require('x')`
    fn required(&mut self) {
        if self.eat("require") && self.eat("(") {
            let specifier = self.string();
            self.passed_on.extend(specifier);
        }
    }

    /// After `module.exports =`.
    fn assigned(&mut self) {
        if !self.eat("{") {
            return self.required();
        }
        loop {
            if self.eat("...") {
                self.required();
                if !self.eat(")") {
                    return;
                }
            } else {
                let Some(name) = self.string().or_else(|| self.word()) else {
                    return;
                };
                if self.eat(":") {
                    self.names.push(name);
                    // Only simple values can be stepped over.
                    if self.string().is_none() && self.word().is_none() {
                        return;
                    }
                    while self.eat(".") {
                        self.word();
                    }
                } else {
                    self.names.push(name);
                }
            }
            if !self.eat(",") {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(text: &str) -> (Vec<String>, Vec<String>) {
        let mut s = Scanner {
            text: text.as_bytes(),
            at: 0,
            names: vec![],
            passed_on: vec![],
        };
        s.run();
        (s.names, s.passed_on)
    }

    #[test]
    fn finds_exports() {
        assert_eq!(
            scan("exports.a = exports.b = 1; exports['c'] = 2; x.exports.d = 3").0,
            ["a", "b", "c"]
        );
        assert_eq!(
            scan("module.exports = { a, 'b': c.d, e: 1, f }").0,
            ["a", "b", "e"]
        );
        assert_eq!(
            scan("// exports.a = 1\n/* exports.b = 1 */ 'exports.c = 1'").0,
            [""; 0]
        );
        assert_eq!(
            scan("Object.defineProperty(exports, '__esModule', {})").0,
            ["__esModule"]
        );
        assert_eq!(
            scan("module.exports = require('./x'); __exportStar(require(\"y\"), exports)").1,
            ["./x", "y"]
        );
        assert_eq!(scan("if (exports.a == 1) {}").0, [""; 0]);
    }
}
