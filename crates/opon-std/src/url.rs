//! The URL Standard's parser and serializer.

/// A URL record.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Url {
    pub scheme: String,
    pub username: String,
    pub password: String,
    /// Serialized. `Some("")` is the empty host.
    pub host: Option<String>,
    pub port: Option<u16>,
    pub path: UrlPath,
    pub query: Option<String>,
    pub fragment: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub enum UrlPath {
    Opaque(String),
    List(Vec<String>),
}
impl Default for UrlPath {
    fn default() -> UrlPath {
        UrlPath::List(Vec::new())
    }
}

/// Where the parser is, and what a setter changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    SchemeStart,
    Scheme,
    NoScheme,
    SpecialRelativeOrAuthority,
    PathOrAuthority,
    Relative,
    RelativeSlash,
    SpecialAuthoritySlashes,
    SpecialAuthorityIgnoreSlashes,
    Authority,
    Host,
    Hostname,
    Port,
    File,
    FileSlash,
    FileHost,
    PathStart,
    Path,
    OpaquePath,
    Query,
    Fragment,
}

fn default_port(scheme: &str) -> Option<u16> {
    Some(match scheme {
        "ftp" => 21,
        "http" | "ws" => 80,
        "https" | "wss" => 443,
        _ => return None,
    })
}
fn is_special_scheme(scheme: &str) -> bool {
    scheme == "file" || default_port(scheme).is_some()
}

// Percent-encode sets, each on top of the one before.
fn in_control_set(b: u8) -> bool {
    !(0x20..=0x7E).contains(&b)
}
fn in_fragment_set(b: u8) -> bool {
    in_control_set(b) || b" \"<>`".contains(&b)
}
fn in_query_set(b: u8) -> bool {
    in_control_set(b) || b" \"#<>".contains(&b)
}
fn in_special_query_set(b: u8) -> bool {
    in_query_set(b) || b == b'\''
}
fn in_path_set(b: u8) -> bool {
    in_query_set(b) || b"?^`{}".contains(&b)
}
fn in_userinfo_set(b: u8) -> bool {
    in_path_set(b) || b"/:;=@[\\]|".contains(&b)
}

fn encode_char(out: &mut String, c: char, in_set: fn(u8) -> bool) {
    for &b in c.encode_utf8(&mut [0; 4]).as_bytes() {
        if in_set(b) {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(b as char);
        }
    }
}
fn encode(text: &str, in_set: fn(u8) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    text.chars().for_each(|c| encode_char(&mut out, c, in_set));
    out
}

pub fn percent_decode(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let digit = |i: usize| bytes.get(i).and_then(|&b| (b as char).to_digit(16));
        if bytes[at] == b'%'
            && let (Some(high), Some(low)) = (digit(at + 1), digit(at + 2))
        {
            out.push((high * 16 + low) as u8);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    out
}

fn is_windows_letter(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && matches!(b[1], b':' | b'|')
}
fn is_normalized_letter(s: &str) -> bool {
    is_windows_letter(s) && s.ends_with(':')
}
fn starts_with_windows_letter(rest: &[char]) -> bool {
    rest.len() >= 2
        && rest[0].is_ascii_alphabetic()
        && matches!(rest[1], ':' | '|')
        && matches!(rest.get(2), None | Some('/' | '\\' | '?' | '#'))
}
fn is_single_dot(s: &str) -> bool {
    s == "." || s.eq_ignore_ascii_case("%2e")
}
fn is_double_dot(s: &str) -> bool {
    ["..", ".%2e", "%2e.", "%2e%2e"]
        .iter()
        .any(|d| s.eq_ignore_ascii_case(d))
}

impl Url {
    pub fn parse(input: &str, base: Option<&Url>) -> Option<Url> {
        let mut url = Url::default();
        let input = input.trim_matches(|c| c <= ' ');
        let done = run(input, base, &mut url, None).is_some();
        done.then_some(url)
    }

    /// Parses `input` as one part of the URL. Leaves it alone if that fails.
    pub fn set(&mut self, input: &str, state: State) {
        let mut copy = self.clone();
        if run(input, None, &mut copy, Some(state)).is_some() {
            *self = copy;
        }
    }

    pub fn is_special(&self) -> bool {
        is_special_scheme(&self.scheme)
    }
    pub fn has_opaque_path(&self) -> bool {
        matches!(self.path, UrlPath::Opaque(_))
    }
    pub fn cannot_have_credentials(&self) -> bool {
        self.host.as_deref().is_none_or(str::is_empty) || self.scheme == "file"
    }
    pub fn set_username(&mut self, text: &str) {
        self.username = encode(text, in_userinfo_set);
    }
    pub fn set_password(&mut self, text: &str) {
        self.password = encode(text, in_userinfo_set);
    }
    pub fn clear_path(&mut self) {
        self.path = UrlPath::default();
    }

    fn segments(&mut self) -> &mut Vec<String> {
        if self.has_opaque_path() {
            self.path = UrlPath::default();
        }
        match &mut self.path {
            UrlPath::List(list) => list,
            UrlPath::Opaque(_) => unreachable!("just replaced"),
        }
    }
    fn shorten_path(&mut self) {
        let is_file = self.scheme == "file";
        let path = self.segments();
        if !(is_file && path.len() == 1 && is_normalized_letter(&path[0])) {
            path.pop();
        }
    }

    pub fn path_text(&self) -> String {
        match &self.path {
            UrlPath::Opaque(path) => path.clone(),
            UrlPath::List(list) => list.iter().flat_map(|s| ["/", s]).collect(),
        }
    }
    pub fn host_text(&self) -> String {
        let host = self.host.clone().unwrap_or_default();
        self.port
            .map_or(host.clone(), |port| format!("{host}:{port}"))
    }
    pub fn href(&self) -> String {
        let mut out = format!("{}:", self.scheme);
        if self.host.is_some() {
            out.push_str("//");
            if !self.username.is_empty() || !self.password.is_empty() {
                out.push_str(&self.username);
                if !self.password.is_empty() {
                    out.push(':');
                    out.push_str(&self.password);
                }
                out.push('@');
            }
            out.push_str(&self.host_text());
        } else if let UrlPath::List(list) = &self.path
            && list.len() > 1
            && list[0].is_empty()
        {
            out.push_str("/.");
        }
        out.push_str(&self.path_text());
        if let Some(query) = &self.query {
            out.push('?');
            out.push_str(query);
        }
        if let Some(fragment) = &self.fragment {
            out.push('#');
            out.push_str(fragment);
        }
        out
    }
    pub fn origin(&self) -> String {
        match &*self.scheme {
            "blob" => match Url::parse(&self.path_text(), None) {
                Some(inner) if matches!(&*inner.scheme, "http" | "https") => inner.origin(),
                _ => "null".into(),
            },
            "ftp" | "http" | "https" | "ws" | "wss" => {
                format!("{}://{}", self.scheme, self.host_text())
            }
            _ => "null".into(),
        }
    }
}

/// The basic URL parser. `None` is failure; with `over`, the state override,
/// also when there is nothing to change.
fn run(input: &str, base: Option<&Url>, url: &mut Url, over: Option<State>) -> Option<()> {
    let input: Vec<char> = input
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let mut state = over.unwrap_or(State::SchemeStart);
    let mut buffer = String::new();
    let (mut at_seen, mut in_brackets, mut password_seen) = (false, false, false);
    let mut at = 0usize;
    // `at` may step back by more than one, but never below the start.
    loop {
        let c = input.get(at).copied();
        let rest = input.get(at + 1..).unwrap_or_default();
        let special = url.is_special();
        let is_slash = c == Some('/') || special && c == Some('\\');
        match state {
            State::SchemeStart => match c {
                Some(c) if c.is_ascii_alphabetic() => {
                    buffer.push(c.to_ascii_lowercase());
                    state = State::Scheme;
                }
                _ if over.is_none() => {
                    state = State::NoScheme;
                    continue;
                }
                _ => return None,
            },
            State::Scheme => match c {
                Some(c) if c.is_ascii_alphanumeric() || "+-.".contains(c) => {
                    buffer.push(c.to_ascii_lowercase());
                }
                Some(':') => {
                    if over.is_some() {
                        let has_parts = !url.username.is_empty()
                            || !url.password.is_empty()
                            || url.port.is_some();
                        if is_special_scheme(&url.scheme) != is_special_scheme(&buffer)
                            || has_parts && buffer == "file"
                            || url.scheme == "file" && url.host.as_deref().is_none_or(str::is_empty)
                        {
                            return Some(());
                        }
                    }
                    url.scheme = std::mem::take(&mut buffer);
                    if over.is_some() {
                        if url.port == default_port(&url.scheme) {
                            url.port = None;
                        }
                        return Some(());
                    }
                    if url.scheme == "file" {
                        state = State::File;
                    } else if url.is_special() && base.is_some_and(|b| b.scheme == url.scheme) {
                        state = State::SpecialRelativeOrAuthority;
                    } else if url.is_special() {
                        state = State::SpecialAuthoritySlashes;
                    } else if rest.first() == Some(&'/') {
                        state = State::PathOrAuthority;
                        at += 1;
                    } else {
                        url.path = UrlPath::Opaque(String::new());
                        state = State::OpaquePath;
                    }
                }
                _ if over.is_none() => {
                    buffer.clear();
                    state = State::NoScheme;
                    at = 0;
                    continue;
                }
                _ => return None,
            },
            State::NoScheme => {
                let base = base?;
                if let UrlPath::Opaque(_) = base.path {
                    if c != Some('#') {
                        return None;
                    }
                    *url = base.clone();
                    url.fragment = Some(String::new());
                    state = State::Fragment;
                } else {
                    state = if base.scheme == "file" {
                        State::File
                    } else {
                        State::Relative
                    };
                    continue;
                }
            }
            State::SpecialRelativeOrAuthority => {
                if c == Some('/') && rest.first() == Some(&'/') {
                    state = State::SpecialAuthorityIgnoreSlashes;
                    at += 1;
                } else {
                    state = State::Relative;
                    continue;
                }
            }
            State::PathOrAuthority => {
                if c == Some('/') {
                    state = State::Authority;
                } else {
                    state = State::Path;
                    continue;
                }
            }
            State::Relative => {
                let base = base?;
                url.scheme = base.scheme.clone();
                let special = url.is_special();
                if c == Some('/') || special && c == Some('\\') {
                    state = State::RelativeSlash;
                } else {
                    let scheme = std::mem::take(&mut url.scheme);
                    *url = Url {
                        scheme,
                        fragment: None,
                        ..base.clone()
                    };
                    match c {
                        Some('?') => {
                            url.query = Some(String::new());
                            state = State::Query;
                        }
                        Some('#') => {
                            url.fragment = Some(String::new());
                            state = State::Fragment;
                        }
                        Some(_) => {
                            url.query = None;
                            url.shorten_path();
                            state = State::Path;
                            continue;
                        }
                        None => {}
                    }
                }
            }
            State::RelativeSlash => {
                if special && matches!(c, Some('/' | '\\')) {
                    state = State::SpecialAuthorityIgnoreSlashes;
                } else if c == Some('/') {
                    state = State::Authority;
                } else {
                    let base = base?;
                    url.username = base.username.clone();
                    url.password = base.password.clone();
                    url.host = base.host.clone();
                    url.port = base.port;
                    state = State::Path;
                    continue;
                }
            }
            State::SpecialAuthoritySlashes => {
                state = State::SpecialAuthorityIgnoreSlashes;
                if c == Some('/') && rest.first() == Some(&'/') {
                    at += 1;
                } else {
                    continue;
                }
            }
            State::SpecialAuthorityIgnoreSlashes => {
                if !matches!(c, Some('/' | '\\')) {
                    state = State::Authority;
                    continue;
                }
            }
            State::Authority => {
                if c == Some('@') {
                    if at_seen {
                        buffer.insert_str(0, "%40");
                    }
                    at_seen = true;
                    for c in std::mem::take(&mut buffer).chars() {
                        if c == ':' && !password_seen {
                            password_seen = true;
                            continue;
                        }
                        let part = if password_seen {
                            &mut url.password
                        } else {
                            &mut url.username
                        };
                        encode_char(part, c, in_userinfo_set);
                    }
                } else if c.is_none() || is_slash || matches!(c, Some('?' | '#')) {
                    if at_seen && buffer.is_empty() {
                        return None;
                    }
                    at -= buffer.chars().count();
                    buffer.clear();
                    state = State::Host;
                    continue;
                } else {
                    buffer.extend(c);
                }
            }
            State::Host | State::Hostname => {
                if over.is_some() && url.scheme == "file" {
                    state = State::FileHost;
                    continue;
                }
                if c == Some(':') && !in_brackets {
                    if buffer.is_empty() || over == Some(State::Hostname) {
                        return None;
                    }
                    url.host = Some(parse_host(&buffer, !special)?);
                    buffer.clear();
                    state = State::Port;
                } else if c.is_none() || is_slash || matches!(c, Some('?' | '#')) {
                    if special && buffer.is_empty() {
                        return None;
                    }
                    let has_parts =
                        !url.username.is_empty() || !url.password.is_empty() || url.port.is_some();
                    if over.is_some() && buffer.is_empty() && has_parts {
                        return None;
                    }
                    url.host = Some(parse_host(&buffer, !special)?);
                    buffer.clear();
                    state = State::PathStart;
                    if over.is_some() {
                        return Some(());
                    }
                    continue;
                } else {
                    in_brackets = c == Some('[') || in_brackets && c != Some(']');
                    buffer.extend(c);
                }
            }
            State::Port => match c {
                Some(c) if c.is_ascii_digit() => buffer.push(c),
                _ if c.is_none() || is_slash || matches!(c, Some('?' | '#')) || over.is_some() => {
                    if !buffer.is_empty() {
                        let port: u32 = buffer.parse().ok()?;
                        let port = u16::try_from(port).ok()?;
                        url.port = (default_port(&url.scheme) != Some(port)).then_some(port);
                        buffer.clear();
                        if over.is_some() {
                            return Some(());
                        }
                    }
                    if over.is_some() {
                        return None;
                    }
                    state = State::PathStart;
                    continue;
                }
                _ => return None,
            },
            State::File => {
                url.scheme = "file".into();
                url.host = Some(String::new());
                if matches!(c, Some('/' | '\\')) {
                    state = State::FileSlash;
                } else if let Some(base) = base.filter(|b| b.scheme == "file") {
                    url.host = base.host.clone();
                    url.path = base.path.clone();
                    url.query = base.query.clone();
                    match c {
                        Some('?') => {
                            url.query = Some(String::new());
                            state = State::Query;
                        }
                        Some('#') => {
                            url.fragment = Some(String::new());
                            state = State::Fragment;
                        }
                        Some(_) => {
                            url.query = None;
                            if starts_with_windows_letter(&input[at..]) {
                                url.path = UrlPath::default();
                            } else {
                                url.shorten_path();
                            }
                            state = State::Path;
                            continue;
                        }
                        None => {}
                    }
                } else {
                    state = State::Path;
                    continue;
                }
            }
            State::FileSlash => {
                if matches!(c, Some('/' | '\\')) {
                    state = State::FileHost;
                } else {
                    if let Some(base) = base.filter(|b| b.scheme == "file") {
                        url.host = base.host.clone();
                        if !starts_with_windows_letter(input.get(at..).unwrap_or_default())
                            && let UrlPath::List(list) = &base.path
                            && let Some(first) = list.first().filter(|f| is_normalized_letter(f))
                        {
                            url.segments().push(first.clone());
                        }
                    }
                    state = State::Path;
                    continue;
                }
            }
            State::FileHost => {
                if matches!(c, None | Some('/' | '\\' | '?' | '#')) {
                    if over.is_none() && is_windows_letter(&buffer) {
                        // A drive, not a host: it is the start of the path.
                        state = State::Path;
                        continue;
                    }
                    if buffer.is_empty() {
                        url.host = Some(String::new());
                    } else {
                        let host = parse_host(&buffer, !special)?;
                        url.host = Some(if host == "localhost" {
                            String::new()
                        } else {
                            host
                        });
                        buffer.clear();
                    }
                    if over.is_some() {
                        return Some(());
                    }
                    state = State::PathStart;
                    continue;
                }
                buffer.extend(c);
            }
            State::PathStart => {
                if special {
                    state = State::Path;
                    if !matches!(c, Some('/' | '\\')) {
                        continue;
                    }
                } else if over.is_none() && c == Some('?') {
                    url.query = Some(String::new());
                    state = State::Query;
                } else if over.is_none() && c == Some('#') {
                    url.fragment = Some(String::new());
                    state = State::Fragment;
                } else if c.is_some() {
                    state = State::Path;
                    if c != Some('/') {
                        continue;
                    }
                } else if over.is_some() && url.host.is_none() {
                    url.segments().push(String::new());
                }
            }
            State::Path => {
                let ends =
                    c.is_none() || is_slash || over.is_none() && matches!(c, Some('?' | '#'));
                if !ends {
                    encode_char(&mut buffer, c.expect("not the end"), in_path_set);
                } else {
                    let mut segment = std::mem::take(&mut buffer);
                    if is_double_dot(&segment) {
                        url.shorten_path();
                        if !is_slash {
                            url.segments().push(String::new());
                        }
                    } else if is_single_dot(&segment) {
                        if !is_slash {
                            url.segments().push(String::new());
                        }
                    } else {
                        let is_file = url.scheme == "file";
                        let path = url.segments();
                        if is_file && path.is_empty() && is_windows_letter(&segment) {
                            segment.replace_range(1.., ":");
                        }
                        path.push(segment);
                    }
                    if c == Some('?') {
                        url.query = Some(String::new());
                        state = State::Query;
                    } else if c == Some('#') {
                        url.fragment = Some(String::new());
                        state = State::Fragment;
                    }
                }
            }
            State::OpaquePath => match c {
                Some('?') => {
                    url.query = Some(String::new());
                    state = State::Query;
                }
                Some('#') => {
                    url.fragment = Some(String::new());
                    state = State::Fragment;
                }
                Some(c) => {
                    if let UrlPath::Opaque(path) = &mut url.path {
                        if c == ' ' && matches!(rest.first(), Some('?' | '#')) {
                            path.push_str("%20");
                        } else {
                            encode_char(path, c, in_control_set);
                        }
                    }
                }
                None => {}
            },
            State::Query => {
                if c.is_none() || over.is_none() && c == Some('#') {
                    if c.is_some() {
                        url.fragment = Some(String::new());
                        state = State::Fragment;
                    }
                } else if let (Some(c), Some(query)) = (c, &mut url.query) {
                    let in_set = if special {
                        in_special_query_set
                    } else {
                        in_query_set
                    };
                    encode_char(query, c, in_set);
                }
            }
            State::Fragment => {
                if let (Some(c), Some(fragment)) = (c, &mut url.fragment) {
                    encode_char(fragment, c, in_fragment_set);
                }
            }
        }
        if c.is_none() {
            return Some(());
        }
        at += 1;
    }
}

// ---------------------------------------------------------------------------
// Hosts

fn parse_host(input: &str, is_opaque: bool) -> Option<String> {
    if let Some(rest) = input.strip_prefix('[') {
        let address = parse_ipv6(rest.strip_suffix(']')?)?;
        return Some(format!("[{}]", ipv6_text(address)));
    }
    let is_forbidden = |c: char| "\0\t\n\r #/:<>?@[\\]^|".contains(c);
    if is_opaque {
        if input.contains(is_forbidden) {
            return None;
        }
        return Some(encode(input, in_control_set));
    }
    let decoded = percent_decode(input.as_bytes());
    let domain = domain_to_ascii(&String::from_utf8_lossy(&decoded))?;
    if domain.is_empty()
        || domain.contains(|c: char| is_forbidden(c) || c <= '\x1F' || c == '%' || c == '\x7F')
    {
        return None;
    }
    if ends_in_number(&domain) {
        let n = parse_ipv4(&domain)?;
        let [a, b, c, d] = n.to_be_bytes();
        return Some(format!("{a}.{b}.{c}.{d}"));
    }
    Some(domain)
}

/// UTS #46 as far as common names need it: compatibility forms and case are
/// folded, labels outside ASCII are written in Punycode.
pub fn domain_to_ascii(domain: &str) -> Option<String> {
    if domain.is_ascii() && !domain.to_ascii_lowercase().contains("xn--") {
        return Some(domain.to_ascii_lowercase());
    }
    let is_ignored = |c: &char| {
        matches!(
            c,
            '\u{AD}' | '\u{200B}' | '\u{2060}' | '\u{FEFF}' | '\u{FE00}'..='\u{FE0F}'
        )
    };
    let lower: String = domain
        .chars()
        .filter(|c| !is_ignored(c))
        .flat_map(char::to_lowercase)
        .collect();
    let units: Vec<u16> = lower.encode_utf16().collect();
    let folded = opon_regexp::unicode::normalize(&units, opon_regexp::unicode::Form::Nfkc);
    let folded: String = String::from_utf16_lossy(&folded)
        .chars()
        .flat_map(char::to_lowercase)
        .collect();
    let mut labels = Vec::new();
    for label in folded.split(['.', '\u{3002}', '\u{FF0E}', '\u{FF61}']) {
        if let Some(code) = label.strip_prefix("xn--") {
            let decoded = punycode_decode(code)?;
            if decoded.is_empty() || decoded.is_ascii() {
                return None;
            }
            labels.push(label.to_string());
        } else if label.is_ascii() {
            labels.push(label.to_string());
        } else {
            if label.contains(char::REPLACEMENT_CHARACTER) {
                return None;
            }
            labels.push(format!("xn--{}", punycode_encode(label)?));
        }
    }
    Some(labels.join("."))
}

mod punycode {
    pub const BASE: u32 = 36;
    pub const T_MIN: u32 = 1;
    pub const T_MAX: u32 = 26;

    pub fn adapt(mut delta: u32, count: u32, is_first: bool) -> u32 {
        delta /= if is_first { 700 } else { 2 };
        delta += delta / count;
        let mut k = 0;
        while delta > (BASE - T_MIN) * T_MAX / 2 {
            delta /= BASE - T_MIN;
            k += BASE;
        }
        k + (BASE - T_MIN + 1) * delta / (delta + 38)
    }
    pub fn threshold(k: u32, bias: u32) -> u32 {
        k.saturating_sub(bias).clamp(T_MIN, T_MAX)
    }
}

fn punycode_encode(label: &str) -> Option<String> {
    use punycode::*;
    let mut out: String = label.chars().filter(char::is_ascii).collect();
    let basic = out.len() as u32;
    if basic > 0 {
        out.push('-');
    }
    let count = label.chars().count() as u32;
    let (mut n, mut delta, mut bias, mut handled) = (128, 0u32, 72, basic);
    while handled < count {
        let next = label.chars().map(|c| c as u32).filter(|&c| c >= n).min()?;
        delta = delta.checked_add((next - n).checked_mul(handled + 1)?)?;
        n = next;
        for c in label.chars().map(|c| c as u32) {
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = threshold(k, bias);
                    let digit = if q < t { q } else { t + (q - t) % (BASE - t) };
                    out.push(match digit {
                        0..26 => (b'a' + digit as u8) as char,
                        _ => (b'0' + digit as u8 - 26) as char,
                    });
                    if q < t {
                        break;
                    }
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                bias = adapt(delta, handled + 1, handled == basic);
                delta = 0;
                handled += 1;
            }
        }
        delta = delta.checked_add(1)?;
        n += 1;
    }
    Some(out)
}

pub fn punycode_decode(input: &str) -> Option<String> {
    use punycode::*;
    let (basic, extended) = input.rsplit_once('-').unwrap_or(("", input));
    let mut out: Vec<char> = basic.chars().collect();
    let (mut n, mut i, mut bias) = (128u32, 0u32, 72);
    let mut digits = extended.bytes().peekable();
    while digits.peek().is_some() {
        let old = i;
        let (mut weight, mut k) = (1u32, BASE);
        loop {
            let digit = match digits.next()? {
                b @ b'a'..=b'z' => b - b'a',
                b @ b'A'..=b'Z' => b - b'A',
                b @ b'0'..=b'9' => b - b'0' + 26,
                _ => return None,
            } as u32;
            i = i.checked_add(digit.checked_mul(weight)?)?;
            let t = threshold(k, bias);
            if digit < t {
                break;
            }
            weight = weight.checked_mul(BASE - t)?;
            k += BASE;
        }
        let count = out.len() as u32 + 1;
        bias = adapt(i - old, count, old == 0);
        n = n.checked_add(i / count)?;
        i %= count;
        out.insert(i as usize, char::from_u32(n)?);
        i += 1;
    }
    Some(out.into_iter().collect())
}

fn ipv4_number(part: &str) -> Option<u64> {
    if part.is_empty() {
        return None;
    }
    let (digits, radix) = match part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        Some(digits) => (digits, 16),
        None if part.len() > 1 && part.starts_with('0') => (&part[1..], 8),
        None => (part, 10),
    };
    if digits.is_empty() {
        return Some(0);
    }
    if !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    Some(u64::from_str_radix(digits, radix).unwrap_or(u64::MAX))
}

fn ends_in_number(domain: &str) -> bool {
    let trimmed = domain.strip_suffix('.').unwrap_or(domain);
    let last = trimmed.rsplit('.').next().unwrap_or("");
    !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) || ipv4_number(last).is_some()
}

fn parse_ipv4(domain: &str) -> Option<u32> {
    let parts: Vec<&str> = domain
        .strip_suffix('.')
        .unwrap_or(domain)
        .split('.')
        .collect();
    if parts.len() > 4 {
        return None;
    }
    let numbers: Vec<u64> = parts
        .iter()
        .map(|p| ipv4_number(p))
        .collect::<Option<_>>()?;
    let (&last, others) = numbers.split_last()?;
    if others.iter().any(|&n| n > 255) || last >= 256u64.pow(5 - numbers.len() as u32) {
        return None;
    }
    let mut address = last;
    for (i, n) in others.iter().enumerate() {
        address += n * 256u64.pow(3 - i as u32);
    }
    u32::try_from(address).ok()
}

fn parse_ipv6(input: &str) -> Option<[u16; 8]> {
    // Rust takes the same syntax, but for zones, which neither allows here.
    let address: std::net::Ipv6Addr = input.parse().ok()?;
    Some(address.segments())
}

fn ipv6_text(pieces: [u16; 8]) -> String {
    // The first of the longest runs of zeros, of two or more.
    let (mut best, mut best_len) = (8, 1);
    let mut i = 0;
    while i < 8 {
        let run = pieces[i..].iter().take_while(|&&p| p == 0).count();
        if run > best_len {
            (best, best_len) = (i, run);
        }
        i += run.max(1);
    }
    let mut out = String::new();
    let mut i = 0;
    while i < 8 {
        if i == best {
            out.push_str(if i == 0 { "::" } else { ":" });
            i += best_len;
            continue;
        }
        out.push_str(&format!("{:x}", pieces[i]));
        if i < 7 {
            out.push(':');
        }
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// application/x-www-form-urlencoded

pub fn parse_form(input: &str) -> Vec<(String, String)> {
    let decode = |s: &str| {
        String::from_utf8_lossy(&percent_decode(s.replace('+', " ").as_bytes())).into_owned()
    };
    input
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(name), decode(value))
        })
        .collect()
}

pub fn write_form(pairs: &[(String, String)]) -> String {
    let encode = |out: &mut String, text: &str| {
        for &b in text.as_bytes() {
            match b {
                b' ' => out.push('+'),
                _ if b.is_ascii_alphanumeric() || b"*-._".contains(&b) => out.push(b as char),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
    };
    let mut out = String::new();
    for (name, value) in pairs {
        if !out.is_empty() {
            out.push('&');
        }
        encode(&mut out, name);
        out.push('=');
        encode(&mut out, value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(input: &str, base: Option<&str>, expected: Option<&str>) {
        let base = base.map(|b| Url::parse(b, None).unwrap());
        let url = Url::parse(input, base.as_ref());
        assert_eq!(url.map(|u| u.href()).as_deref(), expected, "{input}");
    }

    #[test]
    fn absolute() {
        check(
            "HTTP://User:pa ss@EXAMPLE.com:80/a/./b/../c?q=1 2#f g",
            None,
            Some("http://User:pa%20ss@example.com/a/c?q=1%202#f%20g"),
        );
        check("https://a.b:444", None, Some("https://a.b:444/"));
        check("mailto:a@b", None, Some("mailto:a@b"));
        check("file:///C|/x/../..", None, Some("file:///C:/"));
        check("http://0x7f.1/", None, Some("http://127.0.0.1/"));
        check("http://[1:0:0:0:0:0:0:8]/", None, Some("http://[1::8]/"));
        check(
            "http://münchen.de/ä",
            None,
            Some("http://xn--mnchen-3ya.de/%C3%A4"),
        );
        check("web+x:/..//p", None, Some("web+x:/.//p"));
        for bad in [
            "",
            "a",
            "http://",
            "http://a b/",
            "http://a:99999/",
            "http://1.2.3.256/",
            "http://[1::2::3]/",
        ] {
            check(bad, None, None);
        }
    }

    #[test]
    fn relative() {
        let base = Some("http://h/a/b/c?q#f");
        check("d", base, Some("http://h/a/b/d"));
        check("../../../d", base, Some("http://h/d"));
        check("?x", base, Some("http://h/a/b/c?x"));
        check("#y", base, Some("http://h/a/b/c?q#y"));
        check("//other/z", base, Some("http://other/z"));
        check("/r", Some("file:///x/y"), Some("file:///r"));
        check("", base, Some("http://h/a/b/c?q"));
        check("x", Some("mailto:a"), None);
    }

    #[test]
    fn punycode() {
        assert_eq!(punycode_encode("bücher").unwrap(), "bcher-kva");
        assert_eq!(punycode_decode("bcher-kva").unwrap(), "bücher");
        assert_eq!(
            punycode_encode("他们为什么不说中文").unwrap(),
            "ihqwcrb4cv8a8dqg056pqjye"
        );
    }
}
