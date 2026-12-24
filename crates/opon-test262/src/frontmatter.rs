//! The metadata block of a test: `/*--- ... ---*/`, in the subset of YAML that
//! test262 uses. That is a mapping at column 0 whose values are scalars
//! (plain, quoted or block), lists of scalars (`[a, b]` or `- a`), or, for
//! `negative`, a mapping of scalars.

use crate::protocol::Outcome;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    pub flags: Flags,
    pub includes: Vec<String>,
    pub features: Vec<String>,
    pub locale: Vec<String>,
    pub negative: Option<Negative>,
    pub description: String,
    pub esid: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub only_strict: bool,
    pub no_strict: bool,
    pub module: bool,
    pub raw: bool,
    pub is_async: bool,
    pub can_block_is_false: bool,
    pub can_block_is_true: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Negative {
    /// Never `Ok`.
    pub phase: Outcome,
    pub error: String,
}

/// Parses the metadata of a test file.
pub fn parse(source: &str) -> Result<Metadata, String> {
    let (_, rest) = source.split_once("/*---").ok_or("no metadata block")?;
    let (block, _) = rest
        .split_once("---*/")
        .ok_or("metadata block without end")?;
    // Some tests have CR or CRLF line ends on purpose.
    let block = block.replace("\r\n", "\n").replace('\r', "\n");
    // The whole mapping may be indented.
    let first = block.split('\n').find(|line| !is_blank(line)).unwrap_or("");
    let indent = &first[..first.len() - first.trim_start().len()];
    let lines: Vec<&str> = block
        .split('\n')
        .map(|line| line.strip_prefix(indent).unwrap_or(line))
        .collect();

    let mut meta = Metadata::default();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if is_blank(line) {
            continue;
        }
        let (key, value) =
            split_key(line).ok_or_else(|| format!("expected 'key:' but got '{line}'"))?;
        let start = i;
        while i < lines.len() && continues(lines[i]) {
            i += 1;
        }
        let entry = Entry {
            key,
            value,
            body: &lines[start..i],
        };
        match key {
            "flags" => meta.flags = Flags::from_names(&entry.list()?)?,
            "includes" => meta.includes = entry.list()?,
            "features" => meta.features = entry.list()?,
            "locale" => meta.locale = entry.list()?,
            "negative" => meta.negative = Some(entry.negative()?),
            "description" => meta.description = entry.scalar(),
            "esid" => meta.esid = entry.scalar(),
            _ => {}
        }
    }
    Ok(meta)
}

impl Flags {
    fn from_names(names: &[String]) -> Result<Flags, String> {
        let mut flags = Flags::default();
        for name in names {
            match name.as_str() {
                "onlyStrict" => flags.only_strict = true,
                "noStrict" => flags.no_strict = true,
                "module" => flags.module = true,
                "raw" => flags.raw = true,
                "async" => flags.is_async = true,
                "CanBlockIsFalse" => flags.can_block_is_false = true,
                "CanBlockIsTrue" => flags.can_block_is_true = true,
                "generated" | "non-deterministic" => {}
                _ => return Err(format!("unknown flag '{name}'")),
            }
        }
        Ok(flags)
    }
}

fn is_blank(line: &str) -> bool {
    let line = line.trim_start();
    line.is_empty() || line.starts_with('#')
}

/// Whether a line belongs to the entry above. List items and closing brackets
/// may stand at column 0.
fn continues(line: &str) -> bool {
    line.is_empty() || line.starts_with([' ', '\t', ']']) || line == "-" || line.starts_with("- ")
}

fn split_key(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once(':')?;
    let valid = !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let separated = value.is_empty() || value.starts_with([' ', '\t']);
    (valid && separated).then(|| (key, value.trim()))
}

/// Cuts a ` # comment` off a line that is not inside a block scalar.
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    let mut after_space = true;
    for (i, c) in line.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '#') if after_space => return line[..i].trim_end(),
            // An apostrophe inside a word is just that.
            (None, '"' | '\'') if after_space || line[..i].ends_with(['[', ',']) => {
                quote = Some(c);
            }
            _ => {}
        }
        after_space = c.is_whitespace();
    }
    line.trim_end()
}

fn unquote(s: &str) -> Result<String, String> {
    let s = s.trim();
    let mut chars = s.chars();
    match (chars.next(), chars.next_back()) {
        (Some('\''), Some('\'')) => Ok(chars.as_str().replace("''", "'")),
        (Some('"'), Some('"')) => {
            let mut out = String::new();
            while let Some(c) = chars.next() {
                out.push(match c {
                    '\\' => match chars.next() {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some(c) => c,
                        None => return Err(format!("unterminated string {s}")),
                    },
                    c => c,
                });
            }
            Ok(out)
        }
        (Some('\'' | '"'), _) => Err(format!("unterminated string {s}")),
        _ => Ok(s.to_owned()),
    }
}

struct Entry<'a> {
    key: &'a str,
    value: &'a str,
    body: &'a [&'a str],
}

impl Entry<'_> {
    /// A scalar for people to read. Never fails: what cannot be unquoted is
    /// kept as it is.
    fn scalar(&self) -> String {
        if self.value.starts_with(['|', '>']) {
            let indent = self
                .body
                .iter()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.len() - l.trim_start().len())
                .min()
                .unwrap_or(0);
            let lines = self.body.iter().map(|l| l.get(indent..).unwrap_or(""));
            if self.value.starts_with('|') {
                let text: Vec<&str> = lines.collect();
                return text.join("\n").trim_matches('\n').to_owned();
            }
            // Folding: a line end is a space, a blank line is a line end.
            let mut text = String::new();
            for line in lines {
                match line.trim() {
                    "" if !text.is_empty() => text.push('\n'),
                    "" => {}
                    line => {
                        if !text.is_empty() && !text.ends_with('\n') {
                            text.push(' ');
                        }
                        text.push_str(line);
                    }
                }
            }
            return text.trim_end().to_owned();
        }
        let text = self.joined();
        unquote(&text).unwrap_or(text)
    }

    /// The value's lines as one, without comments.
    fn joined(&self) -> String {
        let mut text = strip_comment(self.value).to_owned();
        for line in self.body {
            let line = strip_comment(line).trim();
            if !line.is_empty() {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(line);
            }
        }
        text
    }

    fn list(&self) -> Result<Vec<String>, String> {
        let bad = |what: &str| format!("'{}': {what}", self.key);
        let text = self.joined();
        if text.starts_with('[') {
            let inner = text
                .strip_prefix('[')
                .and_then(|t| t.strip_suffix(']'))
                .ok_or_else(|| bad("list without ']'"))?;
            return split_items(inner)
                .into_iter()
                .filter(|item| !item.trim().is_empty())
                .map(unquote)
                .collect();
        }
        if !strip_comment(self.value).is_empty() {
            return Err(bad("expected a list"));
        }
        let mut items = Vec::new();
        for line in self.body {
            let line = strip_comment(line).trim();
            if line.is_empty() {
                continue;
            }
            let item = line
                .strip_prefix('-')
                .filter(|item| item.starts_with([' ', '\t']))
                .ok_or_else(|| bad(&format!("expected '- item' but got '{line}'")))?;
            items.push(unquote(item)?);
        }
        Ok(items)
    }

    fn negative(&self) -> Result<Negative, String> {
        let mut phase = None;
        let mut error = None;
        for line in self.body {
            let line = strip_comment(line).trim();
            if line.is_empty() {
                continue;
            }
            match split_key(line) {
                Some(("phase", value)) => {
                    phase = Outcome::from_name(&unquote(value)?).filter(|p| *p != Outcome::Ok);
                }
                Some(("type", value)) => error = Some(unquote(value)?),
                _ => return Err(format!("'negative': unexpected '{line}'")),
            }
        }
        Ok(Negative {
            phase: phase.ok_or("'negative' without a valid 'phase'")?,
            error: error.ok_or("'negative' without 'type'")?,
        })
    }
}

/// Splits at commas outside of quotes.
fn split_items(text: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let mut quote = None;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') if text[start..i].trim().is_empty() => quote = Some(c),
            (None, ',') => {
                items.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    items.push(&text[start..]);
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(yaml: &str) -> Metadata {
        try_meta(yaml).unwrap()
    }

    fn try_meta(yaml: &str) -> Result<Metadata, String> {
        parse(&format!("// (c)\n/*---\n{yaml}\n---*/\ncode: [\n"))
    }

    #[test]
    fn typical() {
        let m = meta(
            "esid: sec-x.y\n\
             description: >\n  Some words\n  over lines: two\n\n  # and three\n\
             info: |\n  negative:\n    phase: parse\n  flags: [raw]\n\
             flags: [generated, async, noStrict]\n\
             includes: [a.js, sm/b.js]\n\
             features: [class, Symbol.iterator]\n\
             negative:\n  phase: resolution\n  type: SyntaxError",
        );
        assert_eq!(m.esid, "sec-x.y");
        assert_eq!(m.description, "Some words over lines: two\n# and three");
        assert!(m.flags.is_async && m.flags.no_strict && !m.flags.raw);
        assert_eq!(m.includes, ["a.js", "sm/b.js"]);
        assert_eq!(m.features, ["class", "Symbol.iterator"]);
        assert_eq!(
            m.negative,
            Some(Negative {
                phase: Outcome::Resolution,
                error: "SyntaxError".to_owned()
            })
        );
    }

    #[test]
    fn lists() {
        let expected = ["a", "b-c", "d"];
        for yaml in [
            "features: [a, b-c, d]",
            "features: [a,b-c,d]  # comment",
            "features: [ 'a', \"b-c\", d, ]",
            "features: [\n  a,\n  b-c, # comment\n  d\n]",
            "features:\n  [a, b-c,\n   d]\nesid: x",
            "features:\n  - a\n  - b-c\n  - d",
            "features:\n- a\n- 'b-c' # comment\n\n- d\nesid: x",
            "features:   \n    -   a\n    - b-c\n    - \"d\"",
        ] {
            assert_eq!(
                try_meta(yaml).map(|m| m.features),
                Ok(expected.map(str::to_owned).into()),
                "{yaml}"
            );
        }
        assert!(meta("features: []").features.is_empty());
        assert!(meta("features:").features.is_empty());
        assert_eq!(meta("locale: ['a,b', c]").locale, ["a,b", "c"]);
    }

    #[test]
    fn scalars() {
        let description = |yaml: &str| meta(yaml).description;
        assert_eq!(description("description: a: b, isn't # c"), "a: b, isn't");
        assert_eq!(description("description: a\n  b\n  c"), "a b c");
        assert_eq!(description("description: 'it''s'"), "it's");
        assert_eq!(description("description: \"a \\\"b\\\"\""), "a \"b\"");
        assert_eq!(
            description("description: |\n    a\n      b\n\n    c"),
            "a\n  b\n\nc"
        );
        assert_eq!(description("description: a#b"), "a#b");
        assert_eq!(description("description:\n  later"), "later");
    }

    #[test]
    fn indented_mapping() {
        let m = meta("\n  description: >\n      a\n  flags:\n  - raw\n  features: [x]\n");
        assert_eq!(m.description, "a");
        assert!(m.flags.raw);
        assert_eq!(m.features, ["x"]);
    }

    #[test]
    fn line_ends() {
        for end in ["\r\n", "\r"] {
            let source =
                "/*---\nflags: [raw]\nfeatures: [x]\nnegative:\n  type: E\n  phase: parse\n---*/"
                    .replace('\n', end);
            let m = parse(&source).unwrap();
            assert!(m.flags.raw);
            assert_eq!(m.features, ["x"]);
            assert_eq!(m.negative.unwrap().phase, Outcome::Parse);
        }
    }

    #[test]
    fn errors() {
        assert!(parse("var x;").is_err());
        assert!(parse("/*--- a: b").is_err());
        for yaml in [
            "flags: [nostrict]",
            "flags: raw",
            "flags: [raw",
            "flags:\n  raw",
            "negative: SyntaxError",
            "negative:\n  type: SyntaxError",
            "negative:\n  phase: early\n  type: SyntaxError",
            "just words",
            "features: ['a]",
        ] {
            assert!(try_meta(yaml).is_err(), "{yaml}");
        }
    }
}
