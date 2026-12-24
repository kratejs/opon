//! `url`: the URL Standard's parser. The library keeps a URL as its text and
//! the places where its parts begin, which are in `urlComponents` after each
//! call.

use crate::support::{Binding, Shared, bool_arg, int_arg, methods, set, set_string, string_arg};
use opon_std::url::{State, Url, UrlPath, punycode_decode};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::{Args, Object, Result, Runtime, Value};

pub static BINDING: Binding = Binding { name: "url", init };

const OMITTED: u32 = u32::MAX;

struct Components(Shared<u32>);
impl NativeData for Components {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.0.array);
    }
}

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("domainToASCII", |rt, args| {
                let domain = string_arg(rt, args, 0)?;
                let host = host_of(&domain).unwrap_or_default();
                Ok(rt.string_value(&host))
            }),
            ("domainToUnicode", |rt, args| {
                let domain = string_arg(rt, args, 0)?;
                let host = to_unicode(&host_of(&domain).unwrap_or_default());
                Ok(rt.string_value(&host))
            }),
            ("format", format_url),
            ("getOrigin", |rt, args| {
                let input = string_arg(rt, args, 0)?;
                match Url::parse(&input, None) {
                    Some(url) => Ok(rt.string_value(&url.origin())),
                    None => throw_invalid(rt, &input, None),
                }
            }),
            ("parse", |rt, args| {
                let input = string_arg(rt, args, 0)?;
                let base = optional(rt, args, 1)?;
                match parse(&input, base.as_deref()) {
                    Some(url) => Ok(publish(rt, &url)),
                    None if bool_arg(args, 2) => throw_invalid(rt, &input, base.as_deref()),
                    None => Ok(Value::UNDEFINED),
                }
            }),
            ("canParse", |rt, args| {
                let input = string_arg(rt, args, 0)?;
                let base = optional(rt, args, 1)?;
                Ok(parse(&input, base.as_deref()).is_some().into())
            }),
            ("pathToFileURL", path_to_file_url),
            ("update", update),
        ],
    );
    let components = Shared::uint32(rt, 9);
    set(rt, target, "urlComponents", components.array);
    rt.set_extension(Components(components));
    Ok(())
}

fn optional(rt: &mut Runtime, args: &Args, i: usize) -> Result<Option<String>> {
    if args.get(i).is_undefined() {
        Ok(None)
    } else {
        string_arg(rt, args, i).map(Some)
    }
}

fn parse(input: &str, base: Option<&str>) -> Option<Url> {
    match base {
        Some(base) => Url::parse(input, Some(&Url::parse(base, None)?)),
        None => Url::parse(input, None),
    }
}

#[cold]
pub fn throw_invalid(rt: &mut Runtime, input: &str, base: Option<&str>) -> Result {
    let error = rt.new_error(ErrorKind::Type, "Invalid URL");
    set_string(rt, error, "code", "ERR_INVALID_URL");
    set_string(rt, error, "input", input);
    if let Some(base) = base {
        set_string(rt, error, "base", base);
    }
    rt.throw(error.into())
}

/// Returns the URL's text and leaves the places of its parts for the library.
fn publish(rt: &mut Runtime, url: &Url) -> Value {
    let href = url.href();
    if let Some(components) = rt.extension::<Components>() {
        for (i, value) in components_of(url).into_iter().enumerate() {
            components.0.set(i, value);
        }
    }
    rt.string_value(&href)
}

/// protocol_end, username_end, host_start, host_end, port, pathname_start,
/// search_start, hash_start, scheme_type
fn components_of(url: &Url) -> [u32; 9] {
    let protocol_end = url.scheme.len() + 1;
    let (mut username_end, mut host_start, mut host_end) =
        (protocol_end, protocol_end, protocol_end);
    let mut path = protocol_end;
    if let Some(host) = &url.host {
        username_end = protocol_end + 2 + url.username.len();
        host_start = username_end;
        let mut at = username_end;
        if !url.username.is_empty() || !url.password.is_empty() {
            if !url.password.is_empty() {
                at += 1 + url.password.len();
            }
            // Where the `@` is.
            host_start = at;
            at += 1;
        }
        host_end = at + host.len();
        path = host_end + url.port.map_or(0, |port| port.to_string().len() + 1);
    } else if let UrlPath::List(list) = &url.path
        && list.len() > 1
        && list[0].is_empty()
    {
        // `/.` keeps the path from looking like a host.
        path += 2;
    }
    let mut end = path + url.path_text().len();
    let search = url.query.as_ref().map_or(OMITTED, |query| {
        let start = end;
        end += 1 + query.len();
        start as u32
    });
    let hash = url.fragment.as_ref().map_or(OMITTED, |_| end as u32);
    let scheme = match &*url.scheme {
        "http" => 0,
        "https" => 2,
        "ws" => 3,
        "ftp" => 4,
        "wss" => 5,
        "file" => 6,
        _ => 1,
    };
    [
        protocol_end as u32,
        username_end as u32,
        host_start as u32,
        host_end as u32,
        url.port.map_or(OMITTED, u32::from),
        path as u32,
        search,
        hash,
        scheme,
    ]
}

/// A setter of `URL`: (href, which part, value). Returns the new text, or
/// false if the value is refused.
fn update(rt: &mut Runtime, args: &Args) -> Result {
    let href = string_arg(rt, args, 0)?;
    let value = string_arg(rt, args, 2)?;
    let Some(mut url) = Url::parse(&href, None) else {
        return Ok(Value::FALSE);
    };
    match int_arg(args, 1) {
        0 => url.set(&format!("{value}:"), State::SchemeStart),
        1 if !url.has_opaque_path() => url.set(&value, State::Host),
        2 if !url.has_opaque_path() => url.set(&value, State::Hostname),
        3 if !url.cannot_have_credentials() => {
            if value.is_empty() {
                url.port = None;
            } else {
                url.set(&value, State::Port);
            }
        }
        4 if !url.cannot_have_credentials() => url.set_username(&value),
        5 if !url.cannot_have_credentials() => url.set_password(&value),
        6 if !url.has_opaque_path() => {
            url.clear_path();
            url.set(&value, State::PathStart);
        }
        7 => {
            url.query = None;
            if !value.is_empty() {
                url.query = Some(String::new());
                url.set(value.strip_prefix('?').unwrap_or(&value), State::Query);
            }
        }
        8 => {
            url.fragment = None;
            if !value.is_empty() {
                url.fragment = Some(String::new());
                url.set(value.strip_prefix('#').unwrap_or(&value), State::Fragment);
            }
        }
        9 => match Url::parse(&value, None) {
            Some(new) => url = new,
            None => return Ok(Value::FALSE),
        },
        _ => {}
    }
    Ok(publish(rt, &url))
}

/// (path, isWindows, hostname). The path is absolute already.
fn path_to_file_url(rt: &mut Runtime, args: &Args) -> Result {
    let path = string_arg(rt, args, 0)?;
    let is_windows = bool_arg(args, 1);
    let mut text = String::with_capacity(path.len() + 8);
    text.push_str("file://");
    if is_windows && !path.starts_with(['/', '\\']) {
        text.push('/');
    }
    // What the parser would take for something else, or drop.
    for c in path.chars() {
        match c {
            '%' => text.push_str("%25"),
            '\\' if !is_windows => text.push_str("%5C"),
            '\n' => text.push_str("%0A"),
            '\r' => text.push_str("%0D"),
            '\t' => text.push_str("%09"),
            '?' => text.push_str("%3F"),
            '#' => text.push_str("%23"),
            '[' => text.push_str("%5B"),
            ']' => text.push_str("%5D"),
            '^' => text.push_str("%5E"),
            '|' => text.push_str("%7C"),
            '~' => text.push_str("%7E"),
            c => text.push(c),
        }
    }
    let Some(mut url) = Url::parse(&text, None) else {
        return throw_invalid(rt, &path, None);
    };
    if is_windows && let Some(host) = args.get(2).as_string() {
        url.set(&host.to_rust_string(), State::Hostname);
    }
    Ok(publish(rt, &url))
}

/// A domain as the host of a URL, or nothing if it cannot be one.
fn host_of(domain: &str) -> Option<String> {
    if domain.is_empty() {
        return None;
    }
    let mut url = Url::parse("ws://x", None).expect("valid");
    url.set(domain, State::Hostname);
    let host = url.host?;
    (host != "x" || domain.eq_ignore_ascii_case("x")).then_some(host)
}
pub fn to_unicode(host: &str) -> String {
    let label = |label: &str| match label.strip_prefix("xn--") {
        Some(encoded) => punycode_decode(encoded).unwrap_or(label.to_string()),
        None => label.to_string(),
    };
    host.split('.').map(label).collect::<Vec<_>>().join(".")
}

/// `url.format(url, options)`: (href, hash, unicode, search, auth)
fn format_url(rt: &mut Runtime, args: &Args) -> Result {
    let href = string_arg(rt, args, 0)?;
    let [hash, unicode, search, auth] = [1, 2, 3, 4].map(|i| bool_arg(args, i));
    let Some(mut url) = Url::parse(&href, None) else {
        return Ok(args.get(0));
    };
    if !hash {
        url.fragment = None;
    }
    if unicode && let Some(host) = &url.host {
        url.host = Some(to_unicode(host));
    }
    if !search {
        url.query = None;
    }
    if !auth {
        url.username.clear();
        url.password.clear();
    }
    Ok(rt.string_value(&url.href()))
}
