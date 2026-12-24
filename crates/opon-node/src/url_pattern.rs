//! The URL Pattern Standard, <https://urlpattern.spec.whatwg.org/>: its
//! language, how patterns are written again, and which regular expression a
//! pattern is. Everything that needs the engine is behind [`Engine`].

use opon_regexp::unicode::{is_id_continue, is_id_start};
use opon_std::url::{State, Url, UrlPath};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Component {
    Protocol,
    Username,
    Password,
    Hostname,
    Port,
    Pathname,
    Search,
    Hash,
}
use Component::*;

pub const COMPONENTS: [Component; 8] = [
    Protocol, Username, Password, Hostname, Port, Pathname, Search, Hash,
];

impl Component {
    pub fn name(self) -> &'static str {
        match self {
            Protocol => "protocol",
            Username => "username",
            Password => "password",
            Hostname => "hostname",
            Port => "port",
            Pathname => "pathname",
            Search => "search",
            Hash => "hash",
        }
    }
}

const SPECIAL_SCHEMES: [&str; 6] = ["http", "https", "ws", "wss", "ftp", "file"];

fn default_port(scheme: &str) -> Option<&'static str> {
    Some(match scheme {
        "http" | "ws" => "80",
        "https" | "wss" => "443",
        "ftp" => "21",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Input

/// `URLPatternInit`, by component.
#[derive(Clone, Debug, Default)]
pub struct Init {
    pub parts: [Option<String>; 8],
    pub base_url: Option<String>,
}
#[derive(Clone, Debug)]
pub enum Input {
    Text(String),
    Init(Init),
}

/// The parts of a URL as patterns see them.
pub fn url_parts(url: &Url) -> [String; 8] {
    [
        url.scheme.clone(),
        url.username.clone(),
        url.password.clone(),
        url.host.clone().unwrap_or_default(),
        url.port.map(|p| p.to_string()).unwrap_or_default(),
        url.path_text(),
        url.query.clone().unwrap_or_default(),
        url.fragment.clone().unwrap_or_default(),
    ]
}

impl Init {
    fn has(&self, components: &[Component]) -> bool {
        components.iter().any(|&c| self.parts[c as usize].is_some())
    }

    /// "Process a URLPatternInit" for type "url". Nothing if a part is not
    /// valid.
    pub fn as_url_parts(&self) -> Option<[String; 8]> {
        self.process(true)
            .map(|parts| parts.map(Option::unwrap_or_default))
    }

    /// "Process a URLPatternInit". As URL, parts are made canonical; for a
    /// pattern that happens when it is parsed.
    fn process(&self, as_url: bool) -> Option<[Option<String>; 8]> {
        let mut out: [Option<String>; 8] = Default::default();
        let mut base = None;
        if let Some(text) = &self.base_url {
            let url = Url::parse(text, None)?;
            let from_url = |text: &str| {
                Some(if as_url {
                    text.to_string()
                } else {
                    escape_pattern(text)
                })
            };
            let parts = url_parts(&url);
            // A part comes from the base if no part before it is given.
            // Patterns never take over a name or password.
            for (component, unless) in [
                (Protocol, &[Protocol][..]),
                (Username, &[Protocol, Hostname, Port, Username]),
                (Password, &[Protocol, Hostname, Port, Username, Password]),
                (Hostname, &[Protocol, Hostname]),
                (Port, &[Protocol, Hostname, Port]),
                (Pathname, &[Protocol, Hostname, Port, Pathname]),
                (Search, &[Protocol, Hostname, Port, Pathname, Search]),
                (Hash, &[Protocol, Hostname, Port, Pathname, Search, Hash]),
            ] {
                let is_secret = matches!(component, Username | Password);
                if !self.has(unless) && (as_url || !is_secret) {
                    out[component as usize] = from_url(&parts[component as usize]);
                }
            }
            base = Some(url);
        }
        let given = |c: Component| self.parts[c as usize].as_deref();
        if let Some(protocol) = given(Protocol) {
            let protocol = protocol.strip_suffix(':').unwrap_or(protocol);
            out[Protocol as usize] = Some(if as_url {
                canonical_protocol(protocol)?
            } else {
                protocol.to_string()
            });
        }
        for (component, encode) in [
            (Username, canonical_username as Encode),
            (Password, canonical_password),
            (Hostname, canonical_hostname),
        ] {
            if let Some(value) = given(component) {
                out[component as usize] = Some(if as_url {
                    encode(value)?
                } else {
                    value.to_string()
                });
            }
        }
        let protocol = out[Protocol as usize].clone().unwrap_or_default();
        if let Some(port) = given(Port) {
            out[Port as usize] = Some(if as_url {
                port_for(port, &protocol)?
            } else {
                port.to_string()
            });
        }
        if let Some(pathname) = given(Pathname) {
            let mut pathname = pathname.to_string();
            if let Some(base) = &base
                && !base.has_opaque_path()
                && !is_absolute(&pathname, as_url)
            {
                let path = base.path_text();
                let path = if as_url { path } else { escape_pattern(&path) };
                if let Some(slash) = path.rfind('/') {
                    pathname.insert_str(0, &path[..=slash]);
                }
            }
            if as_url {
                let has_segments = protocol.is_empty() || SPECIAL_SCHEMES.contains(&&*protocol);
                let encode = if has_segments {
                    canonical_pathname
                } else {
                    canonical_opaque_pathname
                };
                pathname = encode(&pathname)?;
            }
            out[Pathname as usize] = Some(pathname);
        }
        for (component, prefix, encode) in [
            (Search, '?', canonical_search as Encode),
            (Hash, '#', canonical_hash),
        ] {
            if let Some(value) = given(component) {
                let value = value.strip_prefix(prefix).unwrap_or(value);
                out[component as usize] = Some(if as_url {
                    encode(value)?
                } else {
                    value.to_string()
                });
            }
        }
        Some(out)
    }
}

fn is_absolute(pathname: &str, as_url: bool) -> bool {
    pathname.starts_with('/')
        || !as_url && (pathname.starts_with("\\/") || pathname.starts_with("{/"))
}

// ---------------------------------------------------------------------------
// Canonical parts. Nothing means that the text cannot be such a part.

type Encode = fn(&str) -> Option<String>;

/// A URL to try parts on.
fn dummy() -> Url {
    Url::parse("https://dummy.invalid/", None).expect("valid")
}

fn canonical_protocol(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    Some(Url::parse(&format!("{value}://dummy.invalid/"), None)?.scheme)
}
fn canonical_username(value: &str) -> Option<String> {
    let mut url = dummy();
    url.set_username(value);
    Some(url.username)
}
fn canonical_password(value: &str) -> Option<String> {
    let mut url = dummy();
    url.set_password(value);
    Some(url.password)
}
fn canonical_hostname(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    let mut url = dummy();
    // Stays like this if the text is refused.
    url.host = None;
    url.set(value, State::Hostname);
    url.host
}
/// For what stands between brackets, piece by piece.
fn canonical_ipv6(value: &str) -> Option<String> {
    let is_valid = value
        .chars()
        .all(|c| c.is_ascii_hexdigit() || matches!(c, '[' | ']' | ':'));
    is_valid.then(|| value.to_ascii_lowercase())
}
fn canonical_port(value: &str) -> Option<String> {
    port_for(value, "")
}
/// A port, or nothing in it if the scheme implies it.
fn port_for(value: &str, scheme: &str) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    // What follows digits is ignored, as by the setter of `URL`.
    let digits: String = value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .take_while(char::is_ascii_digit)
        .collect();
    // Fails for no digits and for more than 65535.
    let port = digits.parse::<u16>().ok()?.to_string();
    Some(if default_port(scheme) == Some(&*port) {
        String::new()
    } else {
        port
    })
}
fn canonical_pathname(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    let mut url = dummy();
    url.clear_path();
    // Something before it keeps `.` and the like in the middle of a path from
    // being taken for the first segment.
    let is_absolute = value.starts_with('/');
    let text = if is_absolute {
        value.to_string()
    } else {
        format!("/-{value}")
    };
    url.set(&text, State::PathStart);
    let path = url.path_text();
    Some(if is_absolute {
        path
    } else {
        path.get(2..).unwrap_or("").to_string()
    })
}
fn canonical_opaque_pathname(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    let mut url = Url::parse("data:", None).expect("valid");
    url.path = UrlPath::Opaque(String::new());
    url.set(value, State::OpaquePath);
    Some(url.path_text())
}
fn canonical_search(value: &str) -> Option<String> {
    let mut url = dummy();
    url.query = Some(String::new());
    url.set(value, State::Query);
    url.query
}
fn canonical_hash(value: &str) -> Option<String> {
    let mut url = dummy();
    url.fragment = Some(String::new());
    url.set(value, State::Fragment);
    url.fragment
}

// ---------------------------------------------------------------------------
// Tokens

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenKind {
    Open,
    Close,
    Regexp,
    Name,
    Char,
    EscapedChar,
    OtherModifier,
    Asterisk,
    End,
    InvalidChar,
}
#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    /// Where it begins, in characters.
    index: usize,
    value: String,
}

fn is_name_char(c: char, is_first: bool) -> bool {
    if is_first {
        matches!(c, '$' | '_') || is_id_start(c.into())
    } else {
        matches!(c, '$' | '\u{200c}' | '\u{200d}') || is_id_continue(c.into())
    }
}

/// Splits a pattern. Mistakes become tokens if `is_lenient`, or else fail.
fn tokenize(input: &[char], is_lenient: bool) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < input.len() {
        // (kind, where the value is, where the next token begins)
        let (kind, value, next) = match input[i] {
            '*' => (TokenKind::Asterisk, i..i + 1, i + 1),
            '+' | '?' => (TokenKind::OtherModifier, i..i + 1, i + 1),
            '{' => (TokenKind::Open, i..i + 1, i + 1),
            '}' => (TokenKind::Close, i..i + 1, i + 1),
            '\\' if i + 1 < input.len() => (TokenKind::EscapedChar, i + 1..i + 2, i + 2),
            ':' => {
                let rest = &input[i + 1..];
                let length = rest
                    .iter()
                    .enumerate()
                    .take_while(|&(n, &c)| is_name_char(c, n == 0))
                    .count();
                let end = i + 1 + length;
                let kind = if length == 0 {
                    TokenKind::InvalidChar
                } else {
                    TokenKind::Name
                };
                (kind, if length == 0 { i..end } else { i + 1..end }, end)
            }
            '(' => match regexp_end(input, i + 1) {
                Some(end) => (TokenKind::Regexp, i + 1..end, end + 1),
                None => (TokenKind::InvalidChar, i..i + 1, i + 1),
            },
            '\\' => (TokenKind::InvalidChar, i..i + 1, i + 1),
            _ => (TokenKind::Char, i..i + 1, i + 1),
        };
        if kind == TokenKind::InvalidChar && !is_lenient {
            return None;
        }
        tokens.push(Token {
            kind,
            index: i,
            value: input[value].iter().collect(),
        });
        i = next;
    }
    tokens.push(Token {
        kind: TokenKind::End,
        index: input.len(),
        value: String::new(),
    });
    Some(tokens)
}

/// Where the parenthesis is that closes the group whose text begins at
/// `start`. Nothing if the group is not allowed: it may have no groups of its
/// own that capture.
fn regexp_end(input: &[char], start: usize) -> Option<usize> {
    let mut depth = 1;
    let mut i = start;
    while i < input.len() {
        let c = input[i];
        if !c.is_ascii() || i == start && c == '?' {
            return None;
        }
        match c {
            '\\' => {
                i += 1;
                if !input.get(i)?.is_ascii() {
                    return None;
                }
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return (i > start).then_some(i);
                }
            }
            '(' => {
                depth += 1;
                if *input.get(i + 1)? != '?' {
                    return None;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

// ---------------------------------------------------------------------------
// Patterns of one component

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modifier {
    None,
    Optional,
    ZeroOrMore,
    OneOrMore,
}
impl Modifier {
    fn text(self) -> &'static str {
        match self {
            Modifier::None => "",
            Modifier::Optional => "?",
            Modifier::ZeroOrMore => "*",
            Modifier::OneOrMore => "+",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PartKind {
    Fixed,
    Regexp,
    SegmentWildcard,
    FullWildcard,
}
#[derive(Clone, Debug)]
struct Part {
    kind: PartKind,
    /// Fixed text, or the source of a regular expression.
    value: String,
    modifier: Modifier,
    name: String,
    prefix: String,
    suffix: String,
}

/// What differs between components.
#[derive(Clone, Copy, Default)]
struct Rules {
    /// Ends what a name without a pattern matches.
    delimiter: Option<char>,
    /// Belongs to the group after it.
    prefix: Option<char>,
    ignore_case: bool,
}
impl Rules {
    fn segment(&self) -> String {
        match self.delimiter {
            Some(c) => format!("[^{}]+?", escape_regexp(&c.to_string())),
            None => "[^]+?".into(),
        }
    }
    fn is_prefix(&self, text: &str) -> bool {
        self.prefix.is_some_and(|p| text.chars().eq([p]))
    }
}

const FULL_WILDCARD: &str = ".*";

struct Parser<'a> {
    tokens: std::iter::Peekable<std::vec::IntoIter<Token>>,
    rules: &'a Rules,
    encode: Encode,
    parts: Vec<Part>,
    pending: String,
    next_number: usize,
}
impl Parser<'_> {
    fn eat(&mut self, kind: TokenKind) -> Option<String> {
        self.tokens.next_if(|t| t.kind == kind).map(|t| t.value)
    }
    fn regexp_or_wildcard(&mut self, has_name: bool) -> Option<String> {
        self.eat(TokenKind::Regexp).or_else(|| {
            if has_name {
                None
            } else {
                self.eat(TokenKind::Asterisk).map(|_| FULL_WILDCARD.into())
            }
        })
    }
    fn modifier(&mut self) -> Modifier {
        match self
            .eat(TokenKind::OtherModifier)
            .or_else(|| self.eat(TokenKind::Asterisk))
            .as_deref()
        {
            Some("?") => Modifier::Optional,
            Some("+") => Modifier::OneOrMore,
            Some(_) => Modifier::ZeroOrMore,
            None => Modifier::None,
        }
    }
    fn text(&mut self) -> String {
        let mut out = String::new();
        while let Some(value) = self
            .eat(TokenKind::Char)
            .or_else(|| self.eat(TokenKind::EscapedChar))
        {
            out.push_str(&value);
        }
        out
    }
    fn flush(&mut self) -> Option<()> {
        if !self.pending.is_empty() {
            let value = (self.encode)(&std::mem::take(&mut self.pending))?;
            self.push_fixed(value, Modifier::None);
        }
        Some(())
    }
    fn push_fixed(&mut self, value: String, modifier: Modifier) {
        let none = String::new;
        let kind = PartKind::Fixed;
        self.parts.push(Part {
            kind,
            value,
            modifier,
            name: none(),
            prefix: none(),
            suffix: none(),
        });
    }

    fn run(mut self) -> Option<Vec<Part>> {
        while self.tokens.peek().is_some_and(|t| t.kind != TokenKind::End) {
            let c = self.eat(TokenKind::Char);
            let name = self.eat(TokenKind::Name);
            let regexp = self.regexp_or_wildcard(name.is_some());
            if name.is_some() || regexp.is_some() {
                let mut prefix = c.unwrap_or_default();
                if !self.rules.is_prefix(&prefix) {
                    self.pending.push_str(&prefix);
                    prefix.clear();
                }
                self.flush()?;
                let modifier = self.modifier();
                self.add(prefix, name, regexp, String::new(), modifier)?;
                continue;
            }
            if let Some(fixed) = c.or_else(|| self.eat(TokenKind::EscapedChar)) {
                self.pending.push_str(&fixed);
                continue;
            }
            self.eat(TokenKind::Open)?;
            let prefix = self.text();
            let name = self.eat(TokenKind::Name);
            let regexp = self.regexp_or_wildcard(name.is_some());
            let suffix = self.text();
            self.eat(TokenKind::Close)?;
            let modifier = self.modifier();
            self.add(prefix, name, regexp, suffix, modifier)?;
        }
        self.flush()?;
        Some(self.parts)
    }

    fn add(
        &mut self,
        prefix: String,
        name: Option<String>,
        regexp: Option<String>,
        suffix: String,
        modifier: Modifier,
    ) -> Option<()> {
        let is_group = name.is_some() || regexp.is_some();
        if !is_group && modifier == Modifier::None {
            self.pending.push_str(&prefix);
            return Some(());
        }
        self.flush()?;
        if !is_group {
            if !prefix.is_empty() {
                let value = (self.encode)(&prefix)?;
                self.push_fixed(value, modifier);
            }
            return Some(());
        }
        let segment = self.rules.segment();
        let (kind, value) = match regexp {
            None => (PartKind::SegmentWildcard, String::new()),
            Some(regexp) if regexp == segment => (PartKind::SegmentWildcard, String::new()),
            Some(regexp) if regexp == FULL_WILDCARD => (PartKind::FullWildcard, String::new()),
            Some(regexp) => (PartKind::Regexp, regexp),
        };
        let name = name.unwrap_or_else(|| {
            self.next_number += 1;
            (self.next_number - 1).to_string()
        });
        if self.parts.iter().any(|p| p.name == name) {
            return None;
        }
        let (prefix, suffix) = ((self.encode)(&prefix)?, (self.encode)(&suffix)?);
        self.parts.push(Part {
            kind,
            value,
            modifier,
            name,
            prefix,
            suffix,
        });
        Some(())
    }
}

fn escape(text: &str, special: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if special.contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
fn escape_regexp(text: &str) -> String {
    escape(text, ".+*?^${}()[]|/\\")
}
fn escape_pattern(text: &str) -> String {
    escape(text, "+*?:{}()\\")
}

/// How a component is matched. Most need no regular expression.
#[derive(Clone, Debug)]
pub enum Matcher {
    Exact(String),
    /// `*`
    Anything,
    Regexp(String),
}
#[derive(Clone, Debug)]
pub struct Compiled {
    /// The pattern in its shortest form.
    pub text: String,
    pub matcher: Matcher,
    pub group_names: Vec<String>,
    pub ignore_case: bool,
    has_regexp_groups: bool,
}

/// What needs the JavaScript engine.
pub trait Engine {
    /// Makes the regular expression of the next component. Returns whether it
    /// is one.
    fn keep(&mut self, compiled: &Compiled) -> bool;
    /// Whether one of `texts` matches.
    fn matches_any(&mut self, compiled: &Compiled, texts: &[&str]) -> Option<bool>;
}

impl Compiled {
    fn new(pattern: &str, encode: Encode, rules: &Rules) -> Option<Compiled> {
        let chars: Vec<char> = pattern.chars().collect();
        let tokens = tokenize(&chars, false)?.into_iter().peekable();
        let pending = String::new();
        let parts = Parser {
            tokens,
            rules,
            encode,
            parts: Vec::new(),
            pending,
            next_number: 0,
        }
        .run()?;
        let matcher = match &parts[..] {
            [] => Matcher::Exact(String::new()),
            [part] if part.kind == PartKind::Fixed && part.modifier == Modifier::None => {
                Matcher::Exact(part.value.clone())
            }
            [part]
                if part.kind == PartKind::FullWildcard
                    && part.modifier == Modifier::None
                    && part.prefix.is_empty()
                    && part.suffix.is_empty() =>
            {
                Matcher::Anything
            }
            _ => Matcher::Regexp(write_regexp(&parts, rules)),
        };
        Some(Compiled {
            text: write_pattern(&parts, rules),
            matcher,
            group_names: parts
                .iter()
                .filter(|p| p.kind != PartKind::Fixed)
                .map(|p| p.name.clone())
                .collect(),
            ignore_case: rules.ignore_case,
            has_regexp_groups: parts.iter().any(|p| p.kind == PartKind::Regexp),
        })
    }
}

/// "Generate a regular expression and name list"
fn write_regexp(parts: &[Part], rules: &Rules) -> String {
    let mut out = String::from("^");
    for part in parts {
        let modifier = part.modifier.text();
        if part.kind == PartKind::Fixed {
            let value = escape_regexp(&part.value);
            match part.modifier {
                Modifier::None => out.push_str(&value),
                _ => out.push_str(&format!("(?:{value}){modifier}")),
            }
            continue;
        }
        let value = match part.kind {
            PartKind::SegmentWildcard => rules.segment(),
            PartKind::FullWildcard => FULL_WILDCARD.into(),
            _ => part.value.clone(),
        };
        let (prefix, suffix) = (escape_regexp(&part.prefix), escape_regexp(&part.suffix));
        let repeats = matches!(part.modifier, Modifier::ZeroOrMore | Modifier::OneOrMore);
        out.push_str(&match (prefix.is_empty() && suffix.is_empty(), repeats) {
            (true, false) => format!("({value}){modifier}"),
            (true, true) => format!("((?:{value}){modifier})"),
            (false, false) => format!("(?:{prefix}({value}){suffix}){modifier}"),
            (false, true) => {
                let optional = if part.modifier == Modifier::ZeroOrMore {
                    "?"
                } else {
                    ""
                };
                format!(
                    "(?:{prefix}((?:{value})(?:{suffix}{prefix}(?:{value}))*){suffix}){optional}"
                )
            }
        });
    }
    out.push('$');
    out
}

/// "Generate a pattern string"
fn write_pattern(parts: &[Part], rules: &Rules) -> String {
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        let modifier = part.modifier.text();
        if part.kind == PartKind::Fixed {
            let value = escape_pattern(&part.value);
            match part.modifier {
                Modifier::None => out.push_str(&value),
                _ => out.push_str(&format!("{{{value}}}{modifier}")),
            }
            continue;
        }
        let previous = i.checked_sub(1).map(|i| &parts[i]);
        let starts_with_digit = |name: &str| name.starts_with(|c: char| c.is_ascii_digit());
        let has_own_name = !starts_with_digit(&part.name);
        let mut needs_group =
            !part.suffix.is_empty() || !part.prefix.is_empty() && !rules.is_prefix(&part.prefix);
        if !needs_group
            && has_own_name
            && part.kind == PartKind::SegmentWildcard
            && part.modifier == Modifier::None
            && let Some(next) = parts.get(i + 1)
            && next.prefix.is_empty()
            && next.suffix.is_empty()
        {
            // What follows would be read as part of the name.
            needs_group = match next.kind {
                PartKind::Fixed => next.value.starts_with(|c| is_name_char(c, false)),
                _ => starts_with_digit(&next.name),
            };
        }
        if !needs_group
            && part.prefix.is_empty()
            && let Some(previous) = previous
            && previous.kind == PartKind::Fixed
            && rules.prefix.is_some_and(|p| previous.value.ends_with(p))
        {
            needs_group = true;
        }
        if needs_group {
            out.push('{');
        }
        out.push_str(&escape_pattern(&part.prefix));
        if has_own_name {
            out.push(':');
            out.push_str(&part.name);
        }
        match part.kind {
            PartKind::Regexp => out.push_str(&format!("({})", part.value)),
            PartKind::SegmentWildcard if !has_own_name => {
                out.push_str(&format!("({})", rules.segment()))
            }
            PartKind::FullWildcard => {
                // An asterisk after a group would be its modifier.
                let is_clear = previous
                    .is_none_or(|p| p.kind == PartKind::Fixed || p.modifier != Modifier::None)
                    || needs_group
                    || !part.prefix.is_empty();
                out.push_str(if !has_own_name && is_clear {
                    "*"
                } else {
                    "(.*)"
                });
            }
            _ => {}
        }
        if part.kind == PartKind::SegmentWildcard
            && has_own_name
            && part.suffix.starts_with(|c| is_name_char(c, false))
        {
            out.push('\\');
        }
        out.push_str(&escape_pattern(&part.suffix));
        if needs_group {
            out.push('}');
        }
        out.push_str(modifier);
    }
    out
}

// ---------------------------------------------------------------------------
// Whole patterns

pub struct Pattern {
    /// In the order of [`COMPONENTS`].
    pub components: [Compiled; 8],
}

impl Pattern {
    /// Nothing if `input` is not a pattern.
    pub fn new(
        input: Input,
        base: Option<&str>,
        ignore_case: bool,
        engine: &mut dyn Engine,
    ) -> Option<Pattern> {
        let init = match (input, base) {
            (Input::Text(text), base) => {
                let mut init = ConstructorParser::run(&text, engine)?;
                if base.is_none() && init.parts[Protocol as usize].is_none() {
                    return None;
                }
                init.base_url = base.map(str::to_string);
                init
            }
            (Input::Init(_), Some(_)) => return None,
            (Input::Init(init), None) => init,
        };
        let mut texts = init
            .process(false)?
            .map(|part| part.unwrap_or_else(|| "*".into()));
        if default_port(&texts[Protocol as usize]) == Some(&*texts[Port as usize]) {
            texts[Port as usize].clear();
        }
        let plain = Rules::default();
        let host = Rules {
            delimiter: Some('.'),
            ..plain
        };
        let cased = Rules {
            ignore_case,
            ..plain
        };
        let path = Rules {
            delimiter: Some('/'),
            prefix: Some('/'),
            ignore_case,
        };
        let mut components = Vec::with_capacity(8);
        for (component, text) in COMPONENTS.into_iter().zip(&texts) {
            let (encode, rules): (Encode, &Rules) = match component {
                Protocol => (canonical_protocol, &plain),
                Username => (canonical_username, &plain),
                Password => (canonical_password, &plain),
                Hostname if is_ipv6(text) => (canonical_ipv6, &host),
                Hostname => (canonical_hostname, &host),
                Port => (canonical_port, &plain),
                Pathname => {
                    let protocol: &Compiled = &components[Protocol as usize];
                    if engine.matches_any(protocol, &SPECIAL_SCHEMES)? {
                        (canonical_pathname, &path)
                    } else {
                        (canonical_opaque_pathname, &cased)
                    }
                }
                Search => (canonical_search, &cased),
                Hash => (canonical_hash, &cased),
            };
            let compiled = Compiled::new(text, encode, rules)?;
            if !engine.keep(&compiled) {
                return None;
            }
            components.push(compiled);
        }
        Some(Pattern {
            components: components.try_into().ok()?,
        })
    }
    pub fn has_regexp_groups(&self) -> bool {
        self.components.iter().any(|c| c.has_regexp_groups)
    }
}

fn is_ipv6(hostname: &str) -> bool {
    ["[", "{[", "\\["]
        .iter()
        .any(|start| hostname.starts_with(start))
        && hostname.chars().nth(1).is_some()
}

/// Finds the components in a pattern for a whole URL.
struct ConstructorParser<'a> {
    input: Vec<char>,
    tokens: Vec<Token>,
    out: Init,
    /// Nothing at first: it is not known yet whether there is a protocol.
    state: Place,
    component_start: usize,
    index: usize,
    group_depth: u32,
    bracket_depth: i32,
    is_special: bool,
    engine: &'a mut dyn Engine,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Init,
    Authority,
    In(Component),
    Done,
}

impl ConstructorParser<'_> {
    fn run(text: &str, engine: &mut dyn Engine) -> Option<Init> {
        let input: Vec<char> = text.chars().collect();
        let tokens = tokenize(&input, true)?;
        let mut parser = ConstructorParser {
            input,
            tokens,
            out: Init::default(),
            state: Place::Init,
            component_start: 0,
            index: 0,
            group_depth: 0,
            bracket_depth: 0,
            is_special: false,
            engine,
        };
        while parser.index < parser.tokens.len() && parser.state != Place::Done {
            if !parser.step()? {
                parser.index += 1;
            }
        }
        let mut out = parser.out;
        // A host without a port has the scheme's, not any.
        if out.parts[Hostname as usize].is_some() {
            out.parts[Port as usize].get_or_insert_default();
        }
        Some(out)
    }

    /// Deals with a token. Returns whether it moved on by itself.
    fn step(&mut self) -> Option<bool> {
        match self.tokens[self.index].kind {
            TokenKind::End => {
                match self.state {
                    // Without a protocol it is relative.
                    Place::Init => {
                        self.index = self.component_start;
                        if self.is_hash_start() {
                            self.change(Place::In(Hash), 1);
                        } else if self.is_search_start() {
                            self.change(Place::In(Search), 1);
                        } else {
                            self.change(Place::In(Pathname), 0);
                        }
                    }
                    // Without a name or password there is only a host.
                    Place::Authority => self.rewind(Hostname),
                    _ => self.change(Place::Done, 0),
                }
                return Some(true);
            }
            TokenKind::Open => {
                self.group_depth += 1;
                return Some(false);
            }
            TokenKind::Close if self.group_depth > 0 => self.group_depth -= 1,
            _ if self.group_depth > 0 => return Some(false),
            _ => {}
        }
        match self.state {
            Place::Init => {
                if self.is_char(self.index, ":") {
                    self.rewind(Protocol);
                    return Some(true);
                }
            }
            Place::In(Protocol) => {
                if self.is_char(self.index, ":") {
                    let protocol =
                        Compiled::new(&self.component(), canonical_protocol, &Rules::default())?;
                    self.is_special = self.engine.matches_any(&protocol, &SPECIAL_SCHEMES)?;
                    if self.is_char(self.index + 1, "/") && self.is_char(self.index + 2, "/") {
                        self.change(Place::Authority, 3);
                    } else if self.is_special {
                        self.change(Place::Authority, 1);
                    } else {
                        self.change(Place::In(Pathname), 1);
                    }
                    return Some(true);
                }
            }
            Place::Authority => {
                if self.is_char(self.index, "@") {
                    self.rewind(Username);
                    return Some(true);
                }
                if self.is_char(self.index, "/") || self.is_search_start() || self.is_hash_start() {
                    self.rewind(Hostname);
                    return Some(true);
                }
            }
            Place::In(Username) if self.is_char(self.index, ":") => {
                self.change(Place::In(Password), 1);
                return Some(true);
            }
            Place::In(Username | Password) if self.is_char(self.index, "@") => {
                self.change(Place::In(Hostname), 1);
                return Some(true);
            }
            Place::In(Hostname) => {
                if self.is_char(self.index, "[") {
                    self.bracket_depth += 1;
                } else if self.is_char(self.index, "]") {
                    self.bracket_depth -= 1;
                } else if self.is_char(self.index, ":") && self.bracket_depth == 0 {
                    self.change(Place::In(Port), 1);
                    return Some(true);
                } else {
                    return Some(self.end_authority());
                }
            }
            Place::In(Port) => return Some(self.end_authority()),
            Place::In(Pathname) if self.is_search_start() => {
                self.change(Place::In(Search), 1);
                return Some(true);
            }
            Place::In(Pathname | Search) if self.is_hash_start() => {
                self.change(Place::In(Hash), 1);
                return Some(true);
            }
            _ => {}
        }
        Some(false)
    }

    /// Goes on with what may follow a host.
    fn end_authority(&mut self) -> bool {
        if self.is_char(self.index, "/") {
            self.change(Place::In(Pathname), 0);
        } else if self.is_search_start() {
            self.change(Place::In(Search), 1);
        } else if self.is_hash_start() {
            self.change(Place::In(Hash), 1);
        } else {
            return false;
        }
        true
    }

    fn change(&mut self, to: Place, skip: usize) {
        if let Place::In(component) = self.state {
            self.out.parts[component as usize] = Some(self.component());
        }
        if self.state != Place::Init && to != Place::Done {
            // Parts that were passed over are empty and not wildcards.
            let from = match self.state {
                Place::In(component) => component as usize,
                _ => Protocol as usize,
            };
            let Place::In(next) = to else {
                return self.go(to, skip);
            };
            let parts = &mut self.out.parts;
            if from < Hostname as usize && next as usize >= Port as usize {
                parts[Hostname as usize].get_or_insert_default();
            }
            if from < Pathname as usize && next as usize >= Search as usize {
                let path = if self.is_special { "/" } else { "" };
                parts[Pathname as usize].get_or_insert_with(|| path.into());
            }
            if from < Search as usize && next == Hash {
                parts[Search as usize].get_or_insert_default();
            }
        }
        self.go(to, skip);
    }
    fn go(&mut self, to: Place, skip: usize) {
        self.state = to;
        self.index += skip;
        self.component_start = self.index;
    }
    fn rewind(&mut self, to: Component) {
        self.index = self.component_start;
        self.state = Place::In(to);
    }

    /// The text from the start of the component to here.
    fn component(&self) -> String {
        let last = self.tokens.len() - 1;
        let [start, end] =
            [self.component_start, self.index].map(|i| self.tokens[i.min(last)].index);
        self.input[start..end].iter().collect()
    }
    /// Whether a token is a character that means only itself.
    fn is_char(&self, index: usize, value: &str) -> bool {
        self.tokens.get(index).is_some_and(|t| {
            t.value == value
                && matches!(
                    t.kind,
                    TokenKind::Char | TokenKind::EscapedChar | TokenKind::InvalidChar
                )
        })
    }
    fn is_hash_start(&self) -> bool {
        self.is_char(self.index, "#")
    }
    fn is_search_start(&self) -> bool {
        if self.is_char(self.index, "?") {
            return true;
        }
        if self.tokens[self.index].value != "?" {
            return false;
        }
        // After a group it is a modifier.
        self.index.checked_sub(1).is_none_or(|i| {
            !matches!(
                self.tokens[i].kind,
                TokenKind::Name | TokenKind::Regexp | TokenKind::Close | TokenKind::Asterisk
            )
        })
    }
}
