//! `package.json`: just enough JSON, and how `exports` and `imports` map
//! names to files.

use std::path::{Path, PathBuf};

/// JSON with the order of keys kept: it matters for conditions.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number,
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn parse(text: &str) -> Option<Json> {
        let mut parser = Parser {
            rest: text.strip_prefix('\u{FEFF}').unwrap_or(text),
            depth: 0,
        };
        let value = parser.value()?;
        parser.space();
        parser.rest.is_empty().then_some(value)
    }
    pub fn get(&self, key: &str) -> Option<&Json> {
        let Json::Object(entries) = self else {
            return None;
        };
        entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    /// The entries of an object; nothing for anything else.
    pub fn entries(&self) -> &[(String, Json)] {
        if let Json::Object(entries) = self {
            entries
        } else {
            &[]
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Json::String(s) = self {
            Some(s)
        } else {
            None
        }
    }
}

struct Parser<'a> {
    rest: &'a str,
    depth: u32,
}
impl Parser<'_> {
    fn space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\r', '\n']);
    }
    fn eat(&mut self, token: &str) -> Option<()> {
        self.space();
        self.rest = self.rest.strip_prefix(token)?;
        Some(())
    }

    fn value(&mut self) -> Option<Json> {
        self.space();
        Some(match self.rest.as_bytes().first()? {
            b'n' => self.eat("null").map(|()| Json::Null)?,
            b't' => self.eat("true").map(|()| Json::Bool(true))?,
            b'f' => self.eat("false").map(|()| Json::Bool(false))?,
            b'"' => Json::String(self.string()?),
            b'[' | b'{' if self.depth == 256 => return None,
            b'[' => {
                self.depth += 1;
                self.eat("[")?;
                let mut items = Vec::new();
                while self.eat("]").is_none() {
                    if !items.is_empty() {
                        self.eat(",")?;
                    }
                    items.push(self.value()?);
                }
                self.depth -= 1;
                Json::Array(items)
            }
            b'{' => {
                self.depth += 1;
                self.eat("{")?;
                let mut entries = Vec::new();
                while self.eat("}").is_none() {
                    if !entries.is_empty() {
                        self.eat(",")?;
                    }
                    self.space();
                    let key = self.string()?;
                    self.eat(":")?;
                    entries.push((key, self.value()?));
                }
                self.depth -= 1;
                Json::Object(entries)
            }
            _ => {
                let end = self
                    .rest
                    .find(|c: char| !c.is_ascii_alphanumeric() && !"+-.".contains(c));
                let (number, rest) = self.rest.split_at(end.unwrap_or(self.rest.len()));
                number.parse::<f64>().ok()?;
                self.rest = rest;
                Json::Number
            }
        })
    }

    fn string(&mut self) -> Option<String> {
        self.rest = self.rest.strip_prefix('"')?;
        let mut units = Vec::new();
        let mut chars = self.rest.char_indices();
        loop {
            let (at, c) = chars.next()?;
            match c {
                '"' => {
                    self.rest = &self.rest[at + 1..];
                    return Some(String::from_utf16_lossy(&units));
                }
                '\\' => {
                    let (at, c) = chars.next()?;
                    units.push(match c {
                        'n' => b'\n' as u16,
                        't' => b'\t' as u16,
                        'r' => b'\r' as u16,
                        'b' => 8,
                        'f' => 12,
                        'u' => {
                            let digits = self.rest.get(at + 1..at + 5)?;
                            chars.nth(3)?;
                            u16::from_str_radix(digits, 16).ok()?
                        }
                        c => c as u16,
                    });
                }
                c => units.extend_from_slice(c.encode_utf16(&mut [0; 2])),
            }
        }
    }
}

/// Where a package is and what its `package.json` says.
pub struct Package {
    pub directory: PathBuf,
    pub json: Json,
}

/// Why a name in `exports` or `imports` has no file.
#[derive(Debug, PartialEq)]
pub enum MapError {
    /// Nothing matches.
    NotExported,
    /// What matches is no valid target.
    InvalidTarget(String),
}

/// What a name maps to.
#[derive(Debug, PartialEq)]
pub enum Target {
    File(PathBuf),
    /// Another package, which `imports` may name.
    Package(String),
}

impl Package {
    /// Reads the `package.json` of a directory. `None` if there is none;
    /// `Err` if it is no JSON.
    pub fn read(directory: &Path) -> Option<Result<Package, PathBuf>> {
        let path = directory.join("package.json");
        let text = std::fs::read(&path).ok()?;
        Some(match Json::parse(&String::from_utf8_lossy(&text)) {
            Some(json) => Ok(Package {
                directory: directory.to_path_buf(),
                json,
            }),
            None => Err(path),
        })
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        self.json.get(key)?.as_str()
    }
    pub fn exports(&self) -> Option<&Json> {
        self.json.get("exports").filter(|e| **e != Json::Null)
    }

    /// `PACKAGE_EXPORTS_RESOLVE`. `subpath` is `.` or begins with `./`.
    pub fn resolve_export(&self, subpath: &str, conditions: &[&str]) -> Result<Target, MapError> {
        let exports = self.exports().ok_or(MapError::NotExported)?;
        let is_map =
            matches!(exports, Json::Object(e) if e.iter().any(|(k, _)| k.starts_with('.')));
        if !is_map {
            if subpath != "." {
                return Err(MapError::NotExported);
            }
            return self
                .target(exports, None, conditions, false)?
                .ok_or(MapError::NotExported);
        }
        self.resolve_map(exports, subpath, conditions, false)
    }

    /// `PACKAGE_IMPORTS_RESOLVE`. `name` begins with `#`.
    pub fn resolve_import(&self, name: &str, conditions: &[&str]) -> Result<Target, MapError> {
        let imports = self.json.get("imports").ok_or(MapError::NotExported)?;
        self.resolve_map(imports, name, conditions, true)
    }

    fn resolve_map(
        &self,
        map: &Json,
        name: &str,
        conditions: &[&str],
        internal: bool,
    ) -> Result<Target, MapError> {
        if !name.contains('*')
            && let Some(target) = map.get(name)
        {
            return self
                .target(target, None, conditions, internal)?
                .ok_or(MapError::NotExported);
        }
        let Json::Object(entries) = map else {
            return Err(MapError::NotExported);
        };
        // The longest text before the star wins, then the longest key.
        let best = entries
            .iter()
            .filter_map(|(key, target)| {
                let (before, after) = key.split_once('*')?;
                let middle = name.strip_prefix(before)?.strip_suffix(after)?;
                (!middle.is_empty()).then_some(((before.len(), key.len()), middle, target))
            })
            .max_by_key(|m| m.0);
        let Some((_, middle, target)) = best else {
            return Err(MapError::NotExported);
        };
        self.target(target, Some(middle), conditions, internal)?
            .ok_or(MapError::NotExported)
    }

    /// `PACKAGE_TARGET_RESOLVE`. `None` means: try the next one.
    fn target(
        &self,
        target: &Json,
        star: Option<&str>,
        conditions: &[&str],
        internal: bool,
    ) -> Result<Option<Target>, MapError> {
        match target {
            Json::String(text) => {
                let full = match star {
                    Some(star) => text.replace('*', star),
                    None => text.clone(),
                };
                let Some(relative) = full.strip_prefix("./") else {
                    if internal && !full.starts_with("../") && !full.starts_with('/') {
                        return Ok(Some(Target::Package(full)));
                    }
                    return Err(MapError::InvalidTarget(text.clone()));
                };
                let leaves = relative.split(['/', '\\']).any(|part| {
                    let part = part.to_ascii_lowercase().replace("%2e", ".");
                    matches!(&*part, "." | ".." | "node_modules")
                });
                if leaves {
                    return Err(MapError::InvalidTarget(text.clone()));
                }
                Ok(Some(Target::File(self.directory.join(relative))))
            }
            Json::Object(entries) => {
                for (condition, target) in entries {
                    if condition == "default" || conditions.contains(&&**condition) {
                        match self.target(target, star, conditions, internal) {
                            Ok(None) => {}
                            found => return found,
                        }
                    }
                }
                Ok(None)
            }
            Json::Array(targets) => {
                let mut last = Err(MapError::NotExported);
                for target in targets {
                    match self.target(target, star, conditions, internal) {
                        Ok(Some(found)) => return Ok(Some(found)),
                        Ok(None) => {}
                        error => last = error,
                    }
                }
                last
            }
            // Explicitly not there.
            Json::Null => Err(MapError::NotExported),
            _ => Err(MapError::InvalidTarget("a value that is no text".into())),
        }
    }
}

/// Splits `@scope/name/sub/path` into the package and `.` or `./sub/path`.
pub fn split_name(specifier: &str) -> Option<(&str, String)> {
    let mut end = specifier.find('/').unwrap_or(specifier.len());
    if specifier.starts_with('@') {
        if end == specifier.len() {
            return None;
        }
        end = specifier[end + 1..]
            .find('/')
            .map_or(specifier.len(), |n| end + 1 + n);
    }
    let (name, rest) = specifier.split_at(end);
    let is_valid = !name.is_empty() && !name.starts_with('.') && !name.contains(['\\', '%']);
    is_valid.then(|| (name, format!(".{rest}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(json: &str) -> Package {
        Package {
            directory: "/p".into(),
            json: Json::parse(json).unwrap(),
        }
    }
    fn file(path: &str) -> Result<Target, MapError> {
        Ok(Target::File(path.into()))
    }

    #[test]
    fn json() {
        let json = Json::parse(r#" {"a": [1, -2.5e3, true, null], "b\n\u00e9": "x", "a": {}} "#);
        let json = json.unwrap();
        assert_eq!(json.get("a"), Some(&Json::Object(vec![])));
        assert_eq!(json.get("b\né").unwrap().as_str(), Some("x"));
        for bad in ["", "{", "[1,]", "{\"a\" 1}", "tru", "1 2", "\"a"] {
            assert_eq!(Json::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn exports() {
        let p = package(
            r#"{"exports": {".": {"import": "./m.mjs", "default": "./m.cjs"}, "./f/*": "./src/*.js",
                "./f/x/*": "./x/*.js", "./f/secret/*": null, "./out": "../out.js"}}"#,
        );
        assert_eq!(p.resolve_export(".", &["import"]), file("/p/m.mjs"));
        assert_eq!(p.resolve_export(".", &["require"]), file("/p/m.cjs"));
        assert_eq!(p.resolve_export("./f/a/b", &[]), file("/p/src/a/b.js"));
        assert_eq!(p.resolve_export("./f/x/b", &[]), file("/p/x/b.js"));
        assert_eq!(
            p.resolve_export("./f/secret/b", &[]),
            Err(MapError::NotExported)
        );
        assert_eq!(
            p.resolve_export("./f/../b", &[]),
            Err(MapError::InvalidTarget("./src/*.js".into()))
        );
        assert!(matches!(
            p.resolve_export("./out", &[]),
            Err(MapError::InvalidTarget(_))
        ));
        let p =
            package(r##"{"exports": ["./a.js"], "imports": {"#x": "other/y", "#z": "./z.js"}}"##);
        assert_eq!(p.resolve_export(".", &[]), file("/p/a.js"));
        assert_eq!(
            p.resolve_import("#x", &[]),
            Ok(Target::Package("other/y".into()))
        );
        assert_eq!(p.resolve_import("#z", &[]), file("/p/z.js"));
    }

    #[test]
    fn names() {
        assert_eq!(split_name("a/b/c"), Some(("a", "./b/c".into())));
        assert_eq!(split_name("@s/a"), Some(("@s/a", ".".into())));
        assert_eq!(split_name("@s/a/b"), Some(("@s/a", "./b".into())));
        assert_eq!(split_name("@s"), None);
    }
}
