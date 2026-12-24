//! `modules`: finding and reading `package.json`, and the compile cache, which
//! compiling fast makes pointless: it is accepted and does nothing.

use crate::support::{Binding, methods, set, set_number, string_arg, throw_code};
use opon_std::url::{Url, percent_decode};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::shape::attr;
use opon_vm::{Args, Object, Result, Runtime, Value};
use std::collections::HashMap;
use std::rc::Rc;

pub static BINDING: Binding = Binding {
    name: "modules",
    init,
};

/// The parts of a `package.json` that loading modules needs. `imports` and
/// `exports` are as in the file, or the text of a string.
struct Package {
    path: String,
    name: Option<String>,
    main: Option<String>,
    kind: &'static str,
    imports: Option<String>,
    exports: Option<String>,
}

/// What has been read, by path. `None` is for a file that is not there.
#[derive(Default)]
struct Cache(HashMap<String, Option<Rc<Package>>>);
impl NativeData for Cache {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, _: &mut Marker) {}
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    rt.set_extension(Cache::default());
    methods(
        rt,
        target,
        &[
            // (path, isESM, base, specifier)
            ("readPackageJSON", |rt, args| {
                let path = string_arg(rt, args, 0)?;
                let context = match (args.get(2).as_string(), args.get(3).as_string()) {
                    (Some(base), Some(specifier)) => {
                        let base = base.to_rust_string();
                        let base = file_path(&base).unwrap_or(base);
                        Some((base, specifier.to_rust_string()))
                    }
                    _ => None,
                };
                let package = read(rt, &path, context)?;
                Ok(serialize(rt, package.as_deref()))
            }),
            ("getNearestParentPackageJSON", |rt, args| {
                let path = string_arg(rt, args, 0)?;
                let package = nearest(rt, &path)?;
                Ok(serialize(rt, package.as_deref()))
            }),
            ("getNearestParentPackageJSONType", |rt, args| {
                let path = string_arg(rt, args, 0)?;
                let kind = nearest(rt, &path)?.map_or("none", |p| p.kind);
                Ok(rt.string_value(kind))
            }),
            // The package, or the last path that was looked at.
            ("getPackageScopeConfig", |rt, args| {
                let url = string_arg(rt, args, 0)?;
                match scope(rt, &url)? {
                    Ok(package) => Ok(serialize(rt, Some(&package))),
                    Err(path) => Ok(rt.string_value(&path)),
                }
            }),
            ("getPackageType", |rt, args| {
                let url = string_arg(rt, args, 0)?;
                Ok(match scope(rt, &url)? {
                    Ok(package) if package.kind != "none" => rt.string_value(package.kind),
                    _ => Value::UNDEFINED,
                })
            }),
            ("enableCompileCache", |rt, _| {
                // `DISABLED`
                Ok(rt.new_array_from(&[Value::int(3)]).into())
            }),
            ("getCompileCacheDir", |_, _| Ok(Value::UNDEFINED)),
            ("flushCompileCache", |_, _| Ok(Value::UNDEFINED)),
            ("getCompileCacheEntry", |_, _| Ok(Value::UNDEFINED)),
            ("saveCompileCacheEntry", |_, _| Ok(Value::UNDEFINED)),
            ("setLazyPathHelpers", set_lazy_path_helpers),
        ],
    );
    let status = rt.new_array();
    for name in ["FAILED", "ENABLED", "ALREADY_ENABLED", "DISABLED"] {
        let name = rt.string_value(name);
        crate::support::push(rt, status, name);
    }
    set(rt, target, "compileCacheStatus", status.into());
    for (part, names) in [
        (
            "cachedCodeTypes",
            &[
                "kCommonJS",
                "kESM",
                "kStrippedTypeScript",
                "kTransformedTypeScript",
                "kTransformedTypeScriptWithSourceMaps",
            ][..],
        ),
        ("moduleFormats", &["kCommonJS", "kModule"]),
    ] {
        let object = rt.new_object_with_proto(None);
        for (i, name) in names.iter().enumerate() {
            set_number(rt, object, name, i as f64);
        }
        set(rt, target, part, object.into());
    }
    Ok(())
}

/// The path that a `file:` URL names.
fn file_path(url: &str) -> Option<String> {
    let url = Url::parse(url, None).filter(|u| u.scheme == "file")?;
    Some(String::from_utf8_lossy(&percent_decode(url.path_text().as_bytes())).into_owned())
}

fn serialize(rt: &mut Runtime, package: Option<&Package>) -> Value {
    let Some(package) = package else {
        return Value::UNDEFINED;
    };
    let list = rt.new_array();
    for part in [
        package.name.as_deref(),
        package.main.as_deref(),
        Some(package.kind),
        package.imports.as_deref(),
        package.exports.as_deref(),
        Some(&*package.path),
    ] {
        let part = part.map_or(Value::UNDEFINED, |part| rt.string_value(part));
        crate::support::push(rt, list, part);
    }
    list.into()
}

fn read(
    rt: &mut Runtime,
    path: &str,
    context: Option<(String, String)>,
) -> Result<Option<Rc<Package>>> {
    let mut cache = rt.extension::<Cache>().expect("made with the binding");
    if let Some(known) = cache.0.get(path) {
        return Ok(known.clone());
    }
    let package = match std::fs::read(path) {
        Err(_) => None,
        Ok(text) => match parse(path, &String::from_utf8_lossy(&text)) {
            Some(package) => Some(Rc::new(package)),
            None => {
                let context = context.map_or(String::new(), |(base, specifier)| {
                    format!(" while importing \"{specifier}\" from {base}")
                });
                let message = format!("Invalid package config {path}{context}.");
                return throw_code(rt, ErrorKind::Error, "ERR_INVALID_PACKAGE_CONFIG", &message);
            }
        },
    };
    cache.0.insert(path.to_string(), package.clone());
    Ok(package)
}

/// Whether a `.js` file is in a package of modules, or in one whose
/// description cannot be read. Without a runtime's cache.
pub fn may_be_module(path: &str) -> bool {
    let ancestors = std::path::Path::new(path).ancestors().skip(1);
    let nearest = ancestors.map(|d| d.join("package.json")).find_map(|file| {
        let text = std::fs::read(&file).ok()?;
        Some(parse(
            &file.to_string_lossy(),
            &String::from_utf8_lossy(&text),
        ))
    });
    match nearest {
        None => false,
        Some(package) => package.is_none_or(|p| p.kind == "module"),
    }
}

/// The package that a file belongs to, whatever directory names there are.
fn nearest(rt: &mut Runtime, path: &str) -> Result<Option<Rc<Package>>> {
    let mut directory = path;
    while let Some(end) = directory.rfind('/') {
        directory = &directory[..end];
        if let Some(package) = read(rt, &format!("{directory}/package.json"), None)? {
            return Ok(Some(package));
        }
    }
    Ok(None)
}

/// The same for a URL, but not beyond `node_modules`.
fn scope(rt: &mut Runtime, url: &str) -> Result<std::result::Result<Rc<Package>, String>> {
    let Some(path) = file_path(url) else {
        return Ok(Err(String::new()));
    };
    let mut directory = &*path;
    let mut last = String::new();
    while let Some(end) = directory.rfind('/') {
        directory = &directory[..end];
        last = format!("{directory}/package.json");
        if directory.ends_with("/node_modules") {
            break;
        }
        if let Some(package) = read(rt, &last, None)? {
            return Ok(Ok(package));
        }
    }
    Ok(Err(last))
}

/// `import.meta.dirname` and `filename`, made when somebody reads them.
fn set_lazy_path_helpers(rt: &mut Runtime, args: &Args) -> Result {
    let Some(meta) = args.get(0).as_object() else {
        return rt.throw_type("meta must be an object");
    };
    let url = string_arg(rt, args, 1)?;
    let path = file_path(&url).unwrap_or_default();
    let directory = match path.rfind('/') {
        Some(0) | None => "/",
        Some(end) => &path[..end],
    };
    for (name, value) in [("dirname", directory), ("filename", &path)] {
        let key = rt.key(name);
        let value = rt.string_value(value);
        rt.put_own(meta, key, value, attr::ALL);
    }
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Reading JSON, just as far as needed: values that are not wanted are only
// checked, and `imports` and `exports` keep their text.

fn parse(path: &str, text: &str) -> Option<Package> {
    let mut package = Package {
        path: path.to_string(),
        name: None,
        main: None,
        kind: "none",
        imports: None,
        exports: None,
    };
    let mut json = Json {
        text: text.strip_prefix('\u{FEFF}').unwrap_or(text),
        at: 0,
        depth: 0,
    };
    json.space();
    if !json.text[json.at..].starts_with('{') {
        return None;
    }
    json.object(|key, value, string| match key {
        "name" => package.name = string,
        "main" => package.main = string,
        "type" => {
            package.kind = match string.as_deref() {
                Some("commonjs") => "commonjs",
                Some("module") => "module",
                _ => "none",
            }
        }
        "imports" | "exports" => {
            let kept = match value.as_bytes().first() {
                Some(b'{' | b'[') => Some(value.to_string()),
                Some(b'"') => string,
                _ => None,
            };
            *(if key == "imports" {
                &mut package.imports
            } else {
                &mut package.exports
            }) = kept;
        }
        _ => {}
    })?;
    json.space();
    (json.at == json.text.len()).then_some(package)
}

struct Json<'a> {
    text: &'a str,
    at: usize,
    depth: u32,
}
impl<'a> Json<'a> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }
    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }
    fn eat(&mut self, token: &str) -> Option<()> {
        self.space();
        self.text[self.at..]
            .starts_with(token)
            .then(|| self.at += token.len())
    }

    /// Calls `f` with each key, the text of its value, and the value itself if
    /// that is a string.
    fn object(&mut self, mut f: impl FnMut(&str, &'a str, Option<String>)) -> Option<()> {
        self.eat("{")?;
        let mut first = true;
        while self.eat("}").is_none() {
            if !std::mem::take(&mut first) {
                self.eat(",")?;
            }
            self.space();
            let key = self.string()?;
            self.eat(":")?;
            self.space();
            let start = self.at;
            let string = self.value()?;
            f(&key, &self.text[start..self.at], string);
        }
        Some(())
    }

    fn value(&mut self) -> Option<Option<String>> {
        self.space();
        self.depth += 1;
        if self.depth > 1000 {
            return None;
        }
        let mut string = None;
        match self.peek()? {
            b'"' => string = Some(self.string()?),
            b'{' => self.object(|_, _, _| {})?,
            b'[' => {
                self.eat("[")?;
                let mut first = true;
                while self.eat("]").is_none() {
                    if !std::mem::take(&mut first) {
                        self.eat(",")?;
                    }
                    self.value()?;
                }
            }
            b't' => self.eat("true")?,
            b'f' => self.eat("false")?,
            b'n' => self.eat("null")?,
            _ => {
                let start = self.at;
                while matches!(
                    self.peek(),
                    Some(b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E')
                ) {
                    self.at += 1;
                }
                self.text[start..self.at].parse::<f64>().ok()?;
            }
        }
        self.depth -= 1;
        Some(string)
    }

    fn string(&mut self) -> Option<String> {
        self.eat("\"")?;
        let start = self.at;
        // Most have nothing special in them.
        let bytes = self.text.as_bytes();
        let end = start
            + bytes[start..]
                .iter()
                .position(|b| matches!(b, b'"' | b'\\' | 0..0x20))?;
        if bytes[end] == b'"' {
            self.at = end + 1;
            return Some(self.text[start..end].to_string());
        }
        let mut units: Vec<u16> = self.text[start..end].encode_utf16().collect();
        self.at = end;
        loop {
            let c = self.text[self.at..].chars().next()?;
            self.at += c.len_utf8();
            match c {
                '"' => return Some(String::from_utf16_lossy(&units)),
                '\\' => {
                    let c = self.peek()?;
                    self.at += 1;
                    units.push(match c {
                        b'n' => 10,
                        b't' => 9,
                        b'r' => 13,
                        b'b' => 8,
                        b'f' => 12,
                        b'"' | b'\\' | b'/' => c as u16,
                        b'u' => {
                            let digits = self.text.get(self.at..self.at + 4)?;
                            self.at += 4;
                            u16::from_str_radix(digits, 16).ok()?
                        }
                        _ => return None,
                    });
                }
                '\0'..'\x20' => return None,
                c => units.extend_from_slice(c.encode_utf16(&mut [0; 2])),
            }
        }
    }
}
