//! Finding tests and choosing which to run.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use crate::frontmatter::{self, Metadata};
use crate::protocol::{Kind, Request};

/// One of the ways a test must be run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    Sloppy,
    Strict,
    Module,
    Raw,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Sloppy => "sloppy",
            Mode::Strict => "strict",
            Mode::Module => "module",
            Mode::Raw => "raw",
        }
    }
}

pub struct Test {
    /// Relative to `test/`, with `/` separators.
    pub path: String,
    /// The error is a defect of the test or of the parser here.
    pub meta: Result<Metadata, String>,
}

impl Test {
    /// Strict and sloppy unless a flag says otherwise.
    pub fn modes(&self) -> &'static [Mode] {
        let Ok(meta) = &self.meta else {
            return &[Mode::Sloppy];
        };
        let flags = &meta.flags;
        if flags.module {
            &[Mode::Module]
        } else if flags.raw {
            &[Mode::Raw]
        } else if flags.only_strict {
            &[Mode::Strict]
        } else if flags.no_strict {
            &[Mode::Sloppy]
        } else {
            &[Mode::Sloppy, Mode::Strict]
        }
    }
}

pub struct Suite {
    /// The absolute path of the test262 checkout.
    pub root: PathBuf,
}

impl Suite {
    pub fn open(dir: &Path) -> Result<Suite, String> {
        let root = fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for part in ["test", "harness/assert.js"] {
            if !root.join(part).exists() {
                return Err(format!(
                    "{} is not a test262 checkout: it has no {part}",
                    root.display()
                ));
            }
        }
        if root.to_str().is_none() {
            return Err(format!("{} is not UTF-8", root.display()));
        }
        Ok(Suite { root })
    }

    pub fn test_path(&self, test: &str) -> PathBuf {
        self.root.join("test").join(test)
    }

    /// The harness files of a test, in evaluation order.
    pub fn includes(&self, meta: &Metadata) -> Vec<PathBuf> {
        if meta.flags.raw {
            return Vec::new();
        }
        let mut names = vec!["assert.js", "sta.js"];
        if meta.flags.is_async {
            names.push("doneprintHandle.js");
        }
        for name in &meta.includes {
            // Some tests name a default file again; running it twice would
            // redefine what other files may have patched.
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        let harness = self.root.join("harness");
        names.into_iter().map(|name| harness.join(name)).collect()
    }

    pub fn request(&self, path: &str, meta: &Metadata, mode: Mode) -> Request {
        let text = |path: PathBuf| path.to_string_lossy().into_owned();
        Request {
            path: text(self.test_path(path)),
            kind: if mode == Mode::Module {
                Kind::Module
            } else {
                Kind::Script
            },
            strict: mode == Mode::Strict,
            is_async: meta.flags.is_async,
            raw: meta.flags.raw,
            includes: self.includes(meta).into_iter().map(text).collect(),
            can_block: !meta.flags.can_block_is_false,
        }
    }

    /// The paths that `selection` selects, sorted.
    pub fn list(&self, selection: &Selection) -> io::Result<Vec<String>> {
        let mut paths = Vec::new();
        let mut dirs = vec![String::new()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(self.test_path(&dir))? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                let path = if dir.is_empty() {
                    name.to_owned()
                } else {
                    format!("{dir}/{name}")
                };
                let mut kind = entry.file_type()?;
                if kind.is_symlink() {
                    kind = fs::metadata(entry.path())?.file_type();
                }
                if kind.is_dir() {
                    if selection.may_enter(&path) {
                        dirs.push(path);
                    }
                } else if name.ends_with(".js")
                    && !name.contains("_FIXTURE")
                    && selection.includes(&path)
                {
                    paths.push(path);
                }
            }
        }
        paths.sort_unstable();
        Ok(paths)
    }

    /// Reads the metadata of many tests, on `threads` threads.
    pub fn load(&self, paths: Vec<String>, threads: usize) -> io::Result<Vec<Test>> {
        const CHUNK: usize = 256;
        let next = AtomicUsize::new(0);
        let read = |path: &String| -> io::Result<_> {
            let source = fs::read(self.test_path(path))
                .map_err(|e| io::Error::new(e.kind(), format!("{path}: {e}")))?;
            Ok(frontmatter::parse(&String::from_utf8_lossy(&source)))
        };
        let work = || -> io::Result<Vec<_>> {
            let mut done = Vec::new();
            loop {
                let start = next.fetch_add(CHUNK, Ordering::Relaxed);
                if start >= paths.len() {
                    return Ok(done);
                }
                let end = paths.len().min(start + CHUNK);
                for (i, path) in paths[start..end].iter().enumerate() {
                    done.push((start + i, read(path)?));
                }
            }
        };
        let mut metas = thread::scope(|scope| {
            let handles: Vec<_> = (0..threads.max(1)).map(|_| scope.spawn(work)).collect();
            let mut all = Vec::with_capacity(paths.len());
            for handle in handles {
                all.extend(handle.join().expect("loader thread panicked")?);
            }
            io::Result::Ok(all)
        })?;
        metas.sort_unstable_by_key(|(i, _)| *i);
        Ok(paths
            .into_iter()
            .zip(metas)
            .map(|(path, (_, meta))| Test { path, meta })
            .collect())
    }
}

/// Which paths to run.
#[derive(Default)]
pub struct Selection {
    pub filters: Vec<Filter>,
    /// Include the ECMA-402 tests even if no filter names them.
    pub intl: bool,
}

impl Selection {
    fn includes(&self, path: &str) -> bool {
        if self.filters.is_empty() {
            return self.intl || !is_intl(path);
        }
        self.filters
            .iter()
            .any(|f| f.matches(path) && (self.intl || f.names_intl() || !is_intl(path)))
    }

    fn may_enter(&self, dir: &str) -> bool {
        self.filters.is_empty() || self.filters.iter().any(|f| f.may_enter(dir))
    }
}

fn is_intl(path: &str) -> bool {
    path.split('/').any(|part| part == "intl402")
}

/// A path or glob relative to `test/`. It selects what it matches and all that
/// is below. `*` and `?` stay within a path component, `**` does not.
pub struct Filter {
    parts: Vec<String>,
}

impl Filter {
    /// Accepts absolute paths and paths that start with `test/` as well.
    pub fn new(text: &str, suite: &Suite) -> Result<Filter, String> {
        let mut rest = text;
        if Path::new(text).is_absolute() {
            let tests = suite.root.join("test");
            rest = tests
                .to_str()
                .and_then(|tests| text.strip_prefix(tests))
                .ok_or_else(|| format!("{text} is outside of {}", tests.display()))?;
        }
        rest = rest.strip_prefix("./").unwrap_or(rest);
        if rest == "test" {
            rest = "";
        }
        rest = rest.strip_prefix("test/").unwrap_or(rest);
        Ok(Filter {
            parts: rest
                .split('/')
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect(),
        })
    }

    pub fn matches(&self, path: &str) -> bool {
        let path: Vec<&str> = path.split('/').collect();
        match_parts(&self.parts, &path)
    }

    fn names_intl(&self) -> bool {
        self.parts.iter().any(|part| part == "intl402")
    }

    /// False only if nothing below `dir` can match.
    fn may_enter(&self, dir: &str) -> bool {
        for (part, name) in self.parts.iter().zip(dir.split('/')) {
            if part == "**" {
                return true;
            }
            if !match_name(part.as_bytes(), name.as_bytes()) {
                return false;
            }
        }
        true
    }
}

/// Whether the pattern matches the path or one of its ancestors.
fn match_parts(pattern: &[String], path: &[&str]) -> bool {
    let Some((first, rest)) = pattern.split_first() else {
        return true;
    };
    if first == "**" {
        return (0..=path.len()).any(|skip| match_parts(rest, &path[skip..]));
    }
    let Some((name, below)) = path.split_first() else {
        return false;
    };
    let bare_name = below.is_empty() && rest.is_empty() && *name == format!("{first}.js");
    bare_name || (match_name(first.as_bytes(), name.as_bytes()) && match_parts(rest, below))
}

fn match_name(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    // Where to resume after a failed match: past the last `*`, one byte later.
    let mut retry = None;
    while n < name.len() {
        match pattern.get(p) {
            Some(b'*') => {
                p += 1;
                retry = Some((p, n));
            }
            Some(&c) if c == b'?' || c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match &mut retry {
                Some((after, from)) => {
                    *from += 1;
                    (p, n) = (*after, *from);
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(text: &str) -> Filter {
        let suite = Suite {
            root: PathBuf::from("/t262"),
        };
        Filter::new(text, &suite).unwrap()
    }

    #[test]
    fn paths() {
        let path = "built-ins/Array/from/x.js";
        for text in [
            "",
            "test",
            "built-ins",
            "built-ins/Array/",
            "test/built-ins/Array",
            "./test/built-ins/Array",
            "/t262/test/built-ins/Array/from/x.js",
            "built-ins/Array/from/x",
        ] {
            assert!(filter(text).matches(path), "{text}");
        }
        for text in [
            "built",
            "Array",
            "built-ins/Arr",
            "built-ins/Array/from/x.js/y",
        ] {
            assert!(!filter(text).matches(path), "{text}");
        }
    }

    #[test]
    fn globs() {
        let path = "built-ins/Array/prototype/map/length.js";
        for text in [
            "*",
            "built-ins/A*y",
            "built-ins/*/prototype",
            "**/map",
            "**/length.js",
            "**/l?ngth.js",
            "built-ins/**/map/*.js",
            "**/*eng*",
            "**",
        ] {
            assert!(filter(text).matches(path), "{text}");
            assert!(filter(text).may_enter("built-ins/Array"), "{text}");
        }
        for text in ["*/map", "**/ma", "built-ins/*/map", "**/length?.js"] {
            assert!(!filter(text).matches(path), "{text}");
        }
        assert!(!filter("language/*").may_enter("built-ins"));
        assert!(!filter("built-ins/B*").may_enter("built-ins/Array"));
    }

    #[test]
    fn intl_is_opt_in() {
        let select = |filters: &[&str], intl, path: &str| {
            let filters = filters.iter().map(|f| filter(f)).collect();
            Selection { filters, intl }.includes(path)
        };
        assert!(!select(&[], false, "intl402/a.js"));
        assert!(!select(&["staging"], false, "staging/intl402/a.js"));
        assert!(select(&[], true, "intl402/a.js"));
        assert!(select(&["intl402"], false, "intl402/a.js"));
        assert!(select(&["staging"], false, "staging/a.js"));
    }

    #[test]
    fn modes() {
        let modes = |flags: &str| {
            let meta = frontmatter::parse(&format!("/*---\nflags: [{flags}]\n---*/"));
            Test {
                path: String::new(),
                meta,
            }
            .modes()
        };
        assert_eq!(modes(""), [Mode::Sloppy, Mode::Strict]);
        assert_eq!(modes("onlyStrict"), [Mode::Strict]);
        assert_eq!(modes("noStrict, async"), [Mode::Sloppy]);
        assert_eq!(modes("module, async"), [Mode::Module]);
        assert_eq!(modes("raw"), [Mode::Raw]);
    }
}
