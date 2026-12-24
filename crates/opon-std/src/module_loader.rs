//! Loads modules from the file system.
//!
//! By default [`FileLoader`] resolves relative and absolute paths and `file:`
//! URLs and nothing else. With [`FileLoader::node`] it does what Node's loaders
//! do: `node_modules`, `package.json`, CommonJS and TypeScript files.
//!
//! A module's key is its absolute path, followed by the query and fragment its
//! specifier had, or the name of a built-in module.

use crate::commonjs;
use crate::package::{MapError, Package, Target, split_name};
use opon_syntax::ErrorKind as SyntaxKind;
use opon_vm::error::ErrorKind;
use opon_vm::eval::ScriptOptions;
use opon_vm::module::{ImportRequest, Loaded, Module, ModuleHost};
use opon_vm::object::NativeData;
use opon_vm::shape::attr;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

#[derive(Default)]
pub struct FileLoader {
    /// Key of the module for which `import.meta.main` is true.
    pub main: RefCell<Option<String>>,
    /// Resolve and load as Node does.
    pub node: bool,
    /// Accept TypeScript syntax that has run-time meaning.
    pub transform_types: bool,
    packages: RefCell<HashMap<PathBuf, Option<Rc<Package>>>>,
}

/// So that other parts of the crate find the loader: the runtime's hook is a
/// trait object.
struct Current(Rc<FileLoader>);
impl NativeData for Current {
    const KIND: opon_vm::cell::Kind = opon_vm::cell::Kind::Internal;
}

/// Makes the runtime load modules as Node does.
pub fn install(rt: &mut Runtime, transform_types: bool) {
    let loader = Rc::new(FileLoader {
        node: true,
        transform_types,
        ..FileLoader::default()
    });
    rt.hooks.modules = Some(loader.clone());
    rt.set_extension(Current(loader));
}

/// The loader that `install` made.
pub fn current(rt: &Runtime) -> Rc<FileLoader> {
    rt.extension::<Current>().expect("installed").0.clone()
}

pub fn set_main(rt: &mut Runtime, key: Option<String>) {
    *current(rt).main.borrow_mut() = key;
}

const TYPESCRIPT: [&str; 3] = ["ts", "mts", "cts"];
/// Node's, but for what only it understands.
const IMPORT_CONDITIONS: [&str; 3] = ["node", "import", "module-sync"];
pub const REQUIRE_CONDITIONS: [&str; 3] = ["node", "require", "module-sync"];

/// What a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Module,
    CommonJs,
    /// What its text looks like: neither the name nor a package says.
    Detect,
    Json,
}

/// Removes `.` and `..` without asking the file system.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// The key of a file given on the command line.
pub fn key_of(path: &str) -> String {
    let path = std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path));
    normalize(&path).to_string_lossy().into_owned()
}

fn extension(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
}
pub fn is_typescript(path: &str) -> bool {
    TYPESCRIPT.contains(&extension(path))
}

/// The file a key names, without a query or fragment.
pub fn path_of(key: &str) -> &str {
    match key.find(['?', '#']) {
        Some(at) if !Path::new(key).exists() => &key[..at],
        _ => key,
    }
}

/// How the file `name` is to be read by the current loader.
pub fn options_for(rt: &Runtime, name: &str) -> ScriptOptions {
    let transform_types = rt
        .extension::<Current>()
        .is_some_and(|c| c.0.transform_types);
    ScriptOptions {
        typescript: is_typescript(name),
        transform_types,
        ..ScriptOptions::default()
    }
}

/// File contents as the parser takes them: valid text without a byte order
/// mark.
pub fn to_source(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.starts_with(b"\xEF\xBB\xBF") {
        bytes.drain(..3);
    }
    match String::from_utf8(bytes) {
        Ok(text) => text.into_bytes(),
        Err(error) => String::from_utf8_lossy(error.as_bytes())
            .into_owned()
            .into_bytes(),
    }
}

/// Throws an error with a `code`, as Node's have.
pub fn throw_code<T>(rt: &mut Runtime, kind: ErrorKind, code: &str, message: &str) -> Result<T> {
    let error = rt.new_error(kind, message);
    let code = rt.string_value(code);
    rt.define_builtin(error, "code", code, attr::ALL);
    rt.throw(error.into())
}

pub fn throw_not_found<T>(
    rt: &mut Runtime,
    what: &str,
    from: Option<&str>,
    code: &str,
) -> Result<T> {
    let mut message = format!("Cannot find {what}");
    if let Some(from) = from {
        message.push_str(&format!(" imported from {from}"));
    }
    throw_code(rt, ErrorKind::Error, code, &message)
}

/// Whether a bare specifier names a module of Node's own.
pub fn is_node_builtin(name: &str) -> bool {
    const NAMES: [&str; 40] = [
        "assert",
        "async_hooks",
        "buffer",
        "child_process",
        "cluster",
        "console",
        "constants",
        "crypto",
        "dgram",
        "diagnostics_channel",
        "dns",
        "domain",
        "events",
        "fs",
        "http",
        "http2",
        "https",
        "inspector",
        "module",
        "net",
        "path",
        "perf_hooks",
        "process",
        "punycode",
        "querystring",
        "readline",
        "repl",
        "stream",
        "string_decoder",
        "sys",
        "timers",
        "tls",
        "trace_events",
        "tty",
        "url",
        "util",
        "v8",
        "vm",
        "worker_threads",
        "zlib",
    ];
    name.starts_with("node:") || NAMES.contains(&name.split('/').next().unwrap_or(name))
}

impl FileLoader {
    /// The package a file belongs to: the nearest directory above it that has
    /// a `package.json`.
    pub fn package_of(&self, rt: &mut Runtime, file: &Path) -> Result<Option<Rc<Package>>> {
        for directory in file.ancestors().skip(1) {
            if directory.ends_with("node_modules") {
                break;
            }
            if let Some(package) = self.package_in(rt, directory)? {
                return Ok(Some(package));
            }
        }
        Ok(None)
    }

    /// The package whose root is `directory`.
    pub fn package_in(&self, rt: &mut Runtime, directory: &Path) -> Result<Option<Rc<Package>>> {
        if let Some(known) = self.packages.borrow().get(directory) {
            return Ok(known.clone());
        }
        let package = match Package::read(directory) {
            Some(Ok(package)) => Some(Rc::new(package)),
            None => None,
            Some(Err(path)) => {
                let message = format!("Invalid package config {}.", path.display());
                return throw_code(rt, ErrorKind::Error, "ERR_INVALID_PACKAGE_CONFIG", &message);
            }
        };
        self.packages
            .borrow_mut()
            .insert(directory.to_path_buf(), package.clone());
        Ok(package)
    }

    pub fn format_of(&self, rt: &mut Runtime, path: &str) -> Result<Format> {
        Ok(match extension(path) {
            "mjs" | "mts" => Format::Module,
            "cjs" | "cts" => Format::CommonJs,
            "json" => Format::Json,
            _ => match self
                .package_of(rt, Path::new(path))?
                .as_deref()
                .and_then(|p| p.text("type"))
            {
                Some("module") => Format::Module,
                Some("commonjs") => Format::CommonJs,
                _ => Format::Detect,
            },
        })
    }

    // --- Resolving --------------------------------------------------------------------

    /// What an import in the file `referrer` means, as `ESM_RESOLVE`.
    pub fn resolve_import(
        &self,
        rt: &mut Runtime,
        specifier: &str,
        referrer: &str,
    ) -> Result<String> {
        if let Some(key) = crate::modules::builtin_key(specifier)
            && (specifier.starts_with("qjs:") || !self.has_package(referrer, specifier))
        {
            return Ok(key.to_string());
        }
        let is_relative = specifier.starts_with("./")
            || specifier.starts_with("../")
            || matches!(specifier, "." | "..");
        if specifier.starts_with('/') || is_relative || specifier.starts_with("file:") {
            let url = specifier.strip_prefix("file://").unwrap_or(specifier);
            let url = url
                .strip_prefix("localhost/")
                .map_or(url, |_| &url["localhost".len()..]);
            let end = url.find(['?', '#']).unwrap_or(url.len());
            let (path, suffix) = url.split_at(end);
            let base = Path::new(referrer).parent().unwrap_or(Path::new("/"));
            // A file may have such characters in its name, or its name may be
            // written as a URL.
            let literal = normalize(&base.join(url));
            if suffix.is_empty() || !literal.is_file() {
                let Some(decoded) = decode_path(path) else {
                    let message = format!(
                        "Invalid module \"{specifier}\" must not include encoded \"/\" or \"\\\" characters imported from {referrer}"
                    );
                    return throw_code(
                        rt,
                        ErrorKind::Type,
                        "ERR_INVALID_MODULE_SPECIFIER",
                        &message,
                    );
                };
                let mut path = normalize(&base.join(decoded));
                if !path.exists() && literal.exists() {
                    path = literal;
                }
                return self.finish(rt, path, suffix, referrer);
            }
            return self.finish(rt, literal, "", referrer);
        }
        if let Some((scheme, _)) = specifier.split_once(':')
            && !scheme.contains('/')
            && scheme != "node"
        {
            let message = format!(
                "Only URLs with a scheme in: file and qjs are supported by the module loader. Received protocol '{scheme}:'"
            );
            return throw_code(
                rt,
                ErrorKind::Error,
                "ERR_UNSUPPORTED_ESM_URL_SCHEME",
                &message,
            );
        }
        let path = self.resolve_package(rt, specifier, Path::new(referrer), &IMPORT_CONDITIONS)?;
        match path {
            Some(path) => self.finish(rt, path, "", referrer),
            None => {
                let name = split_name(specifier).map_or(specifier, |s| s.0);
                throw_missing_package(rt, name, Some(referrer))
            }
        }
    }

    /// The file must exist; links are followed, so that a file is one module.
    fn finish(
        &self,
        rt: &mut Runtime,
        path: PathBuf,
        suffix: &str,
        referrer: &str,
    ) -> Result<String> {
        match path.canonicalize() {
            Ok(real) if real.is_dir() => {
                let message = format!(
                    "Directory import '{}' is not supported resolving ES modules imported from {referrer}",
                    path.display()
                );
                throw_code(rt, ErrorKind::Error, "ERR_UNSUPPORTED_DIR_IMPORT", &message)
            }
            Ok(real) => Ok(real.to_string_lossy().into_owned() + suffix),
            Err(_) => {
                let what = format!("module '{}'", path.display());
                throw_not_found(rt, &what, Some(referrer), "ERR_MODULE_NOT_FOUND")
            }
        }
    }

    fn has_package(&self, referrer: &str, name: &str) -> bool {
        node_modules(Path::new(referrer)).any(|d| d.join(name).is_dir())
    }

    /// `PACKAGE_RESOLVE`, for bare specifiers and those that begin with `#`.
    /// `None` if there is no such package.
    pub fn resolve_package(
        &self,
        rt: &mut Runtime,
        specifier: &str,
        referrer: &Path,
        conditions: &[&str],
    ) -> Result<Option<PathBuf>> {
        if specifier.starts_with('#') {
            let Some(package) = self.package_of(rt, referrer)? else {
                return throw_no_import(rt, specifier, referrer, None);
            };
            return match package.resolve_import(specifier, conditions) {
                Ok(Target::File(path)) => Ok(Some(path)),
                Ok(Target::Package(name)) => self.resolve_package(rt, &name, referrer, conditions),
                Err(_) => throw_no_import(rt, specifier, referrer, Some(&package)),
            };
        }
        let Some((name, subpath)) = split_name(specifier) else {
            let message = format!(
                "Invalid module \"{specifier}\" is not a valid package name imported from {}",
                referrer.display()
            );
            return throw_code(
                rt,
                ErrorKind::Type,
                "ERR_INVALID_MODULE_SPECIFIER",
                &message,
            );
        };
        // A package may import itself by name.
        if let Some(package) = self.package_of(rt, referrer)?
            && package.exports().is_some()
            && package.text("name") == Some(name)
        {
            return self
                .resolve_in(rt, &package, &subpath, conditions, referrer)
                .map(Some);
        }
        for directory in node_modules(referrer) {
            let directory = directory.join(name);
            if !directory.is_dir() {
                continue;
            }
            let package = self.package_in(rt, &directory)?;
            if let Some(package) = &package
                && package.exports().is_some()
            {
                return self
                    .resolve_in(rt, package, &subpath, conditions, referrer)
                    .map(Some);
            }
            if let Some(relative) = subpath.strip_prefix("./") {
                return Ok(Some(directory.join(relative)));
            }
            let main = package.as_ref().and_then(|p| p.text("main")).unwrap_or("");
            return match main_file(&directory, main) {
                Some(path) => Ok(Some(path)),
                None => {
                    let what = format!("package '{}'", directory.display());
                    throw_not_found(rt, &what, referrer.to_str(), "ERR_MODULE_NOT_FOUND")
                }
            };
        }
        Ok(None)
    }

    fn resolve_in(
        &self,
        rt: &mut Runtime,
        package: &Package,
        subpath: &str,
        conditions: &[&str],
        referrer: &Path,
    ) -> Result<PathBuf> {
        let config = package.directory.join("package.json");
        let config = config.display();
        match package.resolve_export(subpath, conditions) {
            Ok(Target::File(path)) => Ok(path),
            Ok(Target::Package(_)) => unreachable!("only `imports` may name packages"),
            Err(MapError::NotExported) => {
                let message = match subpath {
                    "." => format!("No \"exports\" main defined in {config}"),
                    _ => format!(
                        "Package subpath '{subpath}' is not defined by \"exports\" in {config}"
                    ),
                };
                let message = format!("{message} imported from {}", referrer.display());
                throw_code(
                    rt,
                    ErrorKind::Error,
                    "ERR_PACKAGE_PATH_NOT_EXPORTED",
                    &message,
                )
            }
            Err(MapError::InvalidTarget(target)) => {
                let message = format!(
                    "Invalid \"exports\" target \"{target}\" defined for '{subpath}' in the package config {config} imported from {}",
                    referrer.display()
                );
                throw_code(rt, ErrorKind::Error, "ERR_INVALID_PACKAGE_TARGET", &message)
            }
        }
    }
}

fn throw_no_import<T>(
    rt: &mut Runtime,
    specifier: &str,
    referrer: &Path,
    package: Option<&Package>,
) -> Result<T> {
    let package = package.map_or(String::new(), |p| {
        format!(" in package {}", p.directory.join("package.json").display())
    });
    let message = format!(
        "Package import specifier \"{specifier}\" is not defined{package} imported from {}",
        referrer.display()
    );
    throw_code(
        rt,
        ErrorKind::Type,
        "ERR_PACKAGE_IMPORT_NOT_DEFINED",
        &message,
    )
}

pub fn throw_missing_package<T>(rt: &mut Runtime, name: &str, from: Option<&str>) -> Result<T> {
    let mut what = format!("package '{name}'");
    if let Some(from) = from {
        what.push_str(&format!(" imported from {from}"));
    }
    if is_node_builtin(name) {
        what.push_str("; opon does not have the built-in modules of Node");
    }
    throw_not_found(rt, &what, None, "ERR_MODULE_NOT_FOUND")
}

/// The `node_modules` directories that the file sees, nearest first.
pub fn node_modules(file: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    file.ancestors()
        .skip(1)
        .filter(|d| !d.ends_with("node_modules"))
        .map(|d| d.join("node_modules"))
}

/// What a package without `exports` starts with.
pub fn main_file(directory: &Path, main: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if !main.is_empty() {
        for suffix in [
            "",
            ".js",
            ".json",
            ".node",
            "/index.js",
            "/index.json",
            "/index.node",
        ] {
            candidates.push(format!("{}{suffix}", main.trim_end_matches('/')));
        }
    }
    for index in ["index.js", "index.json", "index.node"] {
        candidates.push(index.to_string());
    }
    candidates
        .iter()
        .map(|c| normalize(&directory.join(c)))
        .find(|path| path.is_file())
}

/// Undoes percent encoding. `None` for an encoded slash.
fn decode_path(path: &str) -> Option<String> {
    if !path.contains('%') {
        return Some(path.to_string());
    }
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = (bytes[at] == b'%')
            .then(|| path.get(at + 1..at + 3))
            .flatten();
        match code.and_then(|c| u8::from_str_radix(c, 16).ok()) {
            Some(b'/' | b'\\') => return None,
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

impl ModuleHost for FileLoader {
    fn resolve(&self, rt: &mut Runtime, request: &ImportRequest) -> Result<String> {
        let referrer = request.referrer.unwrap_or("./script");
        let referrer = key_of(path_of(referrer));
        if self.node {
            return self.resolve_import(rt, request.specifier, &referrer);
        }
        let specifier = request
            .specifier
            .strip_prefix("file://")
            .unwrap_or(request.specifier);
        if specifier.starts_with('/') {
            return Ok(normalize(Path::new(specifier))
                .to_string_lossy()
                .into_owned());
        }
        if !specifier.starts_with("./") && !specifier.starts_with("../") {
            return Ok(specifier.to_string());
        }
        let base = Path::new(&referrer).parent().unwrap_or(Path::new("/"));
        Ok(normalize(&base.join(specifier))
            .to_string_lossy()
            .into_owned())
    }

    fn load(&self, rt: &mut Runtime, key: &str, attributes: &[(String, String)]) -> Result<Loaded> {
        if self.node
            && let Some(module) = crate::modules::load(rt, key)
        {
            return Ok(Loaded::Module(module));
        }
        if !Path::new(key).is_absolute() {
            return rt.throw_type(&format!(
                "Failed to resolve module specifier '{key}': relative ones start with '/', './' or '../'"
            ));
        }
        let path = if self.node { path_of(key) } else { key };
        let text = match std::fs::read(path) {
            Ok(text) => text,
            Err(error) => return rt.throw_type(&format!("Cannot load module '{path}': {error}")),
        };
        if !self.node || attributes.iter().any(|a| a.0 == "type") {
            return Ok(Loaded::Source {
                text,
                options: ScriptOptions::default(),
            });
        }
        let options = options_for(rt, path);
        check_types_allowed(rt, path)?;
        match self.format_of(rt, path)? {
            Format::Module => Ok(Loaded::Source {
                text: to_source(text),
                options,
            }),
            Format::Json => commonjs::json_module(rt, key, path, text).map(Loaded::Module),
            Format::CommonJs => commonjs::import(rt, key, path, text).map(Loaded::Module),
            Format::Detect => {
                let text = to_source(text);
                if is_module(&text, &options) {
                    return Ok(Loaded::Source { text, options });
                }
                commonjs::import(rt, key, path, text).map(Loaded::Module)
            }
        }
    }

    fn import_meta(&self, rt: &mut Runtime, module: Module, meta: Object) -> Result<()> {
        let is_file = Path::new(&module.key).is_absolute();
        let url = if is_file {
            key_url(&module.key)
        } else {
            module.key.clone()
        };
        let is_main = self.main.borrow().as_ref() == Some(&module.key);
        let key = rt.key("main");
        rt.put_own(meta, key, is_main.into(), attr::ALL);
        let url = rt.string_value(&url);
        let key = rt.key("url");
        rt.put_own(meta, key, url, attr::ALL);
        if is_file {
            let filename = if self.node {
                path_of(&module.key)
            } else {
                &module.key
            };
            let path = Path::new(filename);
            let dirname = path.parent().unwrap_or(path).to_string_lossy().into_owned();
            for (name, text) in [("filename", filename), ("dirname", &dirname)] {
                let (key, text) = (rt.key(name), rt.string_value(text));
                rt.put_own(meta, key, text, attr::ALL);
            }
        }
        if self.node {
            let referrer = rt.string_value(&module.key);
            let resolve = rt.new_native_closure(meta_resolve, 1, [referrer, Value::UNDEFINED]);
            let key = rt.names.resolve;
            rt.set_function_name(resolve, key, None);
            rt.put_own(meta, key, resolve.into(), attr::ALL);
        }
        Ok(())
    }
}

/// `import.meta.resolve(specifier)`: the URL. As in Node, it does not matter
/// whether there is such a file.
fn meta_resolve(rt: &mut Runtime, args: &Args) -> Result {
    let referrer = args.data(0).as_string().expect("a string").to_rust_string();
    let specifier = rt.to_string(args.get(0))?.to_rust_string();
    let loader = current(rt);
    let is_path = specifier.starts_with(['.', '/']) || specifier.starts_with("file:");
    let key = if is_path {
        let path = specifier.strip_prefix("file://").unwrap_or(&specifier);
        let referrer = key_of(path_of(&referrer));
        let base = Path::new(&referrer).parent().unwrap_or(Path::new("/"));
        normalize(&base.join(path)).to_string_lossy().into_owned()
    } else {
        loader.resolve(
            rt,
            &ImportRequest {
                specifier: &specifier,
                referrer: Some(&referrer),
                attributes: &[],
            },
        )?
    };
    let url = if key.starts_with('/') {
        key_url(&key)
    } else {
        key
    };
    Ok(rt.string_value(&url))
}

/// Node strips types from the program's own files only.
pub fn check_types_allowed(rt: &mut Runtime, path: &str) -> Result<()> {
    if is_typescript(path)
        && Path::new(path)
            .components()
            .any(|c| c.as_os_str() == "node_modules")
    {
        let message = format!(
            "Stripping types is currently unsupported for files under node_modules, for \"{}\"",
            file_url(path)
        );
        return throw_code(
            rt,
            ErrorKind::Error,
            "ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING",
            &message,
        );
    }
    Ok(())
}

/// Whether text that could be either is a module: it is an error as CommonJS
/// but for its module syntax.
pub fn is_module(text: &[u8], options: &ScriptOptions) -> bool {
    use opon_syntax::ast::SourceKind;
    use opon_syntax::names::Names;
    use opon_syntax::{ParseOptions, parse_wtf8};
    let contains = |word: &[u8]| {
        let first = word[0];
        text.iter()
            .enumerate()
            .any(|(i, &b)| b == first && text[i..].starts_with(word))
    };
    if !contains(b"import") && !contains(b"export") && !contains(b"await") {
        return false;
    }
    let parse = |kind| {
        let options = ParseOptions {
            kind,
            typescript: options.typescript,
            transform_types: options.transform_types,
            ..ParseOptions::default()
        };
        parse_wtf8(text, &mut Names::new(), &options)
    };
    let Err(error) = commonjs::check_syntax(text, options) else {
        return false;
    };
    // It says so itself, whatever else is wrong with it.
    if error.message.ends_with("outside a module") {
        return true;
    }
    match parse(SourceKind::Module) {
        Ok(_) => true,
        Err(other) => {
            other.kind == SyntaxKind::Syntax
                && parse(SourceKind::Script).is_err_and(|e| e.message.ends_with("outside a module"))
        }
    }
}

/// The URL of a module.
pub fn key_url(key: &str) -> String {
    let path = path_of(key);
    file_url(path) + &key[path.len()..]
}

/// `pathToFileURL`
pub fn file_url(path: &str) -> String {
    let mut out = String::from("file://");
    for &byte in path.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.!~*'()@:&=+$,;".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
