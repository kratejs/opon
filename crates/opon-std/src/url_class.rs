//! `URL` and `URLSearchParams`.

use crate::encoding::instance_prototype;
use crate::host::{class, prototype};
use crate::url::{State, Url, UrlPath, parse_form, write_form};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::function::{NativeFn, is_callable};
use opon_vm::heap::Marker;
use opon_vm::object::{Data, NativeData, Object};
use opon_vm::realm::Intrinsic;
use opon_vm::shape::attr;
use opon_vm::symbol::PropertyKey;
use opon_vm::{Args, Result, Runtime, Value};

struct UrlData {
    url: Url,
    /// Its `searchParams`, once somebody asked for it.
    params: Value,
}
impl NativeData for UrlData {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.params);
    }
}

struct Params {
    pairs: Vec<(String, String)>,
    /// The `URL` they belong to, or undefined.
    owner: Value,
}
impl NativeData for Params {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.owner);
    }
}

fn constructor_of(rt: &mut Runtime, proto: Object) -> Value {
    let key = rt.names.constructor;
    rt.get(proto, key).expect("a data property")
}

/// An accessor that `for`-`in` finds, as the web's.
fn accessor(
    rt: &mut Runtime,
    proto: Object,
    name: &str,
    get: NativeFn,
    set: Option<NativeFn>,
    magic: i32,
) {
    let key = rt.key(name);
    rt.define_accessor(proto, key, Some(get), set, magic);
    if let Ok(Some(property)) = rt.get_own_property(proto, key) {
        let attrs = attr::ACCESSOR | attr::CONFIGURABLE | attr::ENUMERABLE;
        rt.put_own(proto, key, property.value, attrs);
    }
}

fn methods(rt: &mut Runtime, o: Object, list: &[(&str, u32, NativeFn)]) {
    for &(name, length, f) in list {
        let key = rt.key(name);
        let f = rt.new_native_function(key, length, f, 0);
        rt.put_own(o, key, f.into(), attr::ALL);
    }
}

fn text(rt: &mut Runtime, value: Value) -> Result<String> {
    Ok(rt.to_string(value)?.to_rust_string())
}

fn need(rt: &mut Runtime, args: &Args, count: usize, names: &str) -> Result<()> {
    if args.len() >= count {
        return Ok(());
    }
    let s = if count > 1 { "arguments" } else { "argument" };
    crate::module_loader::throw_code(
        rt,
        ErrorKind::Type,
        "ERR_MISSING_ARGS",
        &format!("The {names} {s} must be specified"),
    )
}

// ---------------------------------------------------------------------------
// URL

const HREF: i32 = 0;
const ORIGIN: i32 = 1;
const PROTOCOL: i32 = 2;
const USERNAME: i32 = 3;
const PASSWORD: i32 = 4;
const HOST: i32 = 5;
const HOSTNAME: i32 = 6;
const PORT: i32 = 7;
const PATHNAME: i32 = 8;
const SEARCH: i32 = 9;
const SEARCH_PARAMS: i32 = 10;
const HASH: i32 = 11;
const PARTS: [&str; 12] = [
    "href",
    "origin",
    "protocol",
    "username",
    "password",
    "host",
    "hostname",
    "port",
    "pathname",
    "search",
    "searchParams",
    "hash",
];

pub fn url(rt: &mut Runtime) -> Value {
    let proto = prototype::<class::Url>(rt, |rt, proto| {
        let ctor = rt.new_constructor("URL", 1, new_url, proto);
        methods(rt, ctor, &[("canParse", 1, can_parse), ("parse", 1, parse)]);
        for (magic, name) in PARTS.iter().enumerate() {
            let magic = magic as i32;
            let set = (magic != ORIGIN && magic != SEARCH_PARAMS).then_some(set_part as NativeFn);
            accessor(rt, proto, name, get_part, set, magic);
        }
        methods(
            rt,
            proto,
            &[("toString", 0, get_href), ("toJSON", 0, get_href)],
        );
        rt.define_tag(proto, "URL");
    });
    constructor_of(rt, proto)
}

/// The URL that arguments `input` and `base` name.
fn parse_args(rt: &mut Runtime, args: &Args) -> Result<(String, Option<String>, Option<Url>)> {
    need(rt, args, 1, "\"url\"")?;
    let input = text(rt, args.get(0))?;
    let base = match args.get(1) {
        Value::UNDEFINED => None,
        base => Some(text(rt, base)?),
    };
    let url = match &base {
        Some(base) => Url::parse(base, None).and_then(|base| Url::parse(&input, Some(&base))),
        None => Url::parse(&input, None),
    };
    Ok((input, base, url))
}

fn new_url(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "URL")?;
    let (input, base, url) = parse_args(rt, args)?;
    let Some(url) = url else {
        let error = rt.new_error(ErrorKind::Type, "Invalid URL");
        let code = rt.string_value("ERR_INVALID_URL");
        rt.define_builtin(error, "code", code, attr::ALL);
        let input = rt.string_value(&input);
        rt.define_builtin(error, "input", input, attr::ALL);
        if let Some(base) = base {
            let base = rt.string_value(&base);
            rt.define_builtin(error, "base", base, attr::ALL);
        }
        return rt.throw(error.into());
    };
    let proto = instance_prototype(rt, args)?;
    Ok(rt
        .new_native(
            Some(proto),
            UrlData {
                url,
                params: Value::UNDEFINED,
            },
        )
        .into())
}

fn can_parse(rt: &mut Runtime, args: &Args) -> Result {
    Ok(parse_args(rt, args)?.2.is_some().into())
}
fn parse(rt: &mut Runtime, args: &Args) -> Result {
    let Some(parsed) = parse_args(rt, args)?.2 else {
        return Ok(Value::NULL);
    };
    url(rt);
    let proto = prototype::<class::Url>(rt, |_, _| {});
    Ok(rt
        .new_native(
            Some(proto),
            UrlData {
                url: parsed,
                params: Value::UNDEFINED,
            },
        )
        .into())
}

fn this_url(rt: &mut Runtime, args: &Args) -> Result<Data<UrlData>> {
    match args.this.as_object().and_then(|o| o.data::<UrlData>()) {
        Some(data) => Ok(data),
        None => rt.throw_type("Receiver must be an instance of class URL"),
    }
}

fn get_href(rt: &mut Runtime, args: &Args) -> Result {
    let href = this_url(rt, args)?.url.href();
    Ok(rt.string_value(&href))
}

fn part_text(url: &Url, part: i32) -> String {
    // An empty part has no sign in front of it.
    let marked = |mark: char, text: &Option<String>| match text.as_deref() {
        None | Some("") => String::new(),
        Some(text) => format!("{mark}{text}"),
    };
    match part {
        HREF => url.href(),
        ORIGIN => url.origin(),
        PROTOCOL => format!("{}:", url.scheme),
        USERNAME => url.username.clone(),
        PASSWORD => url.password.clone(),
        HOST => url.host_text(),
        HOSTNAME => url.host.clone().unwrap_or_default(),
        PORT => url.port.map(|p| p.to_string()).unwrap_or_default(),
        PATHNAME => url.path_text(),
        SEARCH => marked('?', &url.query),
        _ => marked('#', &url.fragment),
    }
}

fn get_part(rt: &mut Runtime, args: &Args) -> Result {
    let mut data = this_url(rt, args)?;
    if args.magic() != SEARCH_PARAMS {
        let text = part_text(&data.url, args.magic());
        return Ok(rt.string_value(&text));
    }
    if data.params.is_undefined() {
        let pairs = parse_form(data.url.query.as_deref().unwrap_or(""));
        data.params = new_params(rt, pairs, args.this).into();
    }
    Ok(data.params)
}

fn set_part(rt: &mut Runtime, args: &Args) -> Result {
    let value = text(rt, args.get(0))?;
    let mut data = this_url(rt, args)?;
    let url = &mut data.url;
    match args.magic() {
        HREF => match Url::parse(&value, None) {
            Some(parsed) => *url = parsed,
            None => {
                return crate::module_loader::throw_code(
                    rt,
                    ErrorKind::Type,
                    "ERR_INVALID_URL",
                    "Invalid URL",
                );
            }
        },
        PROTOCOL => url.set(&format!("{value}:"), State::SchemeStart),
        USERNAME if !url.cannot_have_credentials() => url.set_username(&value),
        PASSWORD if !url.cannot_have_credentials() => url.set_password(&value),
        HOST if !url.has_opaque_path() => url.set(&value, State::Host),
        HOSTNAME if !url.has_opaque_path() => url.set(&value, State::Hostname),
        PORT if !url.cannot_have_credentials() => {
            if value.is_empty() {
                url.port = None;
            } else {
                url.set(&value, State::Port);
            }
        }
        PATHNAME if !url.has_opaque_path() => {
            url.clear_path();
            url.set(&value, State::PathStart);
        }
        SEARCH => {
            url.query = None;
            if !value.is_empty() {
                url.query = Some(String::new());
                url.set(value.strip_prefix('?').unwrap_or(&value), State::Query);
            }
        }
        HASH => {
            url.fragment = None;
            if !value.is_empty() {
                url.fragment = Some(String::new());
                url.set(value.strip_prefix('#').unwrap_or(&value), State::Fragment);
            }
        }
        _ => {}
    }
    if let (HREF | SEARCH, Some(params)) = (args.magic(), data.params.as_object())
        && let Some(mut params) = params.data::<Params>()
    {
        params.pairs = parse_form(data.url.query.as_deref().unwrap_or(""));
    }
    Ok(Value::UNDEFINED)
}

/// The parts of a `URL`, for whoever shows it: names and texts. The text of
/// `searchParams` is that of the query.
pub fn url_parts(o: Object) -> Option<Vec<(&'static str, String)>> {
    let data = o.data::<UrlData>()?;
    let text = |i: usize| match i as i32 {
        SEARCH_PARAMS => data.url.query.clone().unwrap_or_default(),
        part => part_text(&data.url, part),
    };
    Some(
        PARTS
            .iter()
            .enumerate()
            .map(|(i, name)| (*name, text(i)))
            .collect(),
    )
}

/// The names and values of a `URLSearchParams`, likewise.
pub fn params_pairs(o: Object) -> Option<Vec<(String, String)>> {
    o.data::<Params>().map(|p| p.pairs.clone())
}

// ---------------------------------------------------------------------------
// URLSearchParams

pub fn url_search_params(rt: &mut Runtime) -> Value {
    let proto = params_prototype(rt);
    constructor_of(rt, proto)
}

fn params_prototype(rt: &mut Runtime) -> Object {
    prototype::<class::UrlSearchParams>(rt, |rt, proto| {
        rt.new_constructor("URLSearchParams", 0, new_url_search_params, proto);
        methods(
            rt,
            proto,
            &[
                ("append", 2, append),
                ("delete", 1, delete),
                ("get", 1, get),
                ("getAll", 1, get_all),
                ("has", 1, has),
                ("set", 2, set),
                ("sort", 0, sort),
                ("toString", 0, to_string),
                ("forEach", 1, for_each),
                ("keys", 0, |rt, args| new_iterator(rt, args, KEYS)),
                ("values", 0, |rt, args| new_iterator(rt, args, VALUES)),
                ("entries", 0, |rt, args| new_iterator(rt, args, ENTRIES)),
            ],
        );
        let entries = rt.get_str(proto, "entries").expect("just defined");
        let iterator = PropertyKey::symbol(rt.symbols.iterator);
        rt.put_own(proto, iterator, entries, attr::HIDDEN);
        accessor(
            rt,
            proto,
            "size",
            |rt, args| Ok(this_params(rt, args)?.pairs.len().into()),
            None,
            0,
        );
        rt.define_tag(proto, "URLSearchParams");
    })
}

fn new_params(rt: &mut Runtime, pairs: Vec<(String, String)>, owner: Value) -> Object {
    let proto = params_prototype(rt);
    rt.new_native(Some(proto), Params { pairs, owner })
}

fn new_url_search_params(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "URLSearchParams")?;
    let init = args.get(0);
    let mut pairs = Vec::new();
    match init.as_object() {
        Some(o) => {
            let key = PropertyKey::symbol(rt.symbols.iterator);
            if let Some(method) = rt.get_method(init, key)? {
                let iterator = rt.iterator_from_method(init, method)?;
                while let Some(entry) = iterator.step(rt)? {
                    let pair = if entry.is_object() {
                        rt.iterate_to_list(entry)?
                    } else {
                        opon_vm::List::new(rt)
                    };
                    if pair.len() != 2 {
                        return crate::module_loader::throw_code(
                            rt,
                            ErrorKind::Type,
                            "ERR_INVALID_TUPLE",
                            "Each query pair must be an iterable [name, value] tuple",
                        );
                    }
                    let name = text(rt, pair[0])?;
                    pairs.push((name, text(rt, pair[1])?));
                }
            } else {
                for &name in rt.enumerable_own_names(o)?.iter() {
                    let key = rt.to_property_key(name)?;
                    let value = rt.get(o, key)?;
                    let name = text(rt, name)?;
                    pairs.push((name, text(rt, value)?));
                }
            }
        }
        None if init.is_undefined() => {}
        None => {
            let query = text(rt, init)?;
            pairs = parse_form(query.strip_prefix('?').unwrap_or(&query));
        }
    }
    let proto = instance_prototype(rt, args)?;
    Ok(rt
        .new_native(
            Some(proto),
            Params {
                pairs,
                owner: Value::UNDEFINED,
            },
        )
        .into())
}

fn this_params(rt: &mut Runtime, args: &Args) -> Result<Data<Params>> {
    match args.this.as_object().and_then(|o| o.data::<Params>()) {
        Some(data) => Ok(data),
        None => rt.throw_type("Value of \"this\" must be of type URLSearchParams"),
    }
}

/// Writes changed parameters back to their URL.
fn update(data: Data<Params>) {
    if let Some(mut owner) = data.owner.as_object().and_then(|o| o.data::<UrlData>()) {
        let query = write_form(&data.pairs);
        owner.url.query = Some(query).filter(|q| !q.is_empty());
        if owner.url.query.is_none()
            && owner.url.fragment.is_none()
            && let UrlPath::Opaque(path) = &mut owner.url.path
        {
            path.truncate(path.trim_end_matches(' ').len());
        }
    }
}

fn append(rt: &mut Runtime, args: &Args) -> Result {
    let mut data = this_params(rt, args)?;
    need(rt, args, 2, "\"name\" and \"value\"")?;
    let pair = (text(rt, args.get(0))?, text(rt, args.get(1))?);
    data.pairs.push(pair);
    update(data);
    Ok(Value::UNDEFINED)
}
fn delete(rt: &mut Runtime, args: &Args) -> Result {
    let mut data = this_params(rt, args)?;
    need(rt, args, 1, "\"name\"")?;
    let name = text(rt, args.get(0))?;
    let value = match args.get(1) {
        Value::UNDEFINED => None,
        value => Some(text(rt, value)?),
    };
    data.pairs
        .retain(|p| p.0 != name || value.as_ref().is_some_and(|v| *v != p.1));
    update(data);
    Ok(Value::UNDEFINED)
}
fn get(rt: &mut Runtime, args: &Args) -> Result {
    let data = this_params(rt, args)?;
    need(rt, args, 1, "\"name\"")?;
    let name = text(rt, args.get(0))?;
    let found = data.pairs.iter().find(|p| p.0 == name).map(|p| p.1.clone());
    Ok(found.map_or(Value::NULL, |v| rt.string_value(&v)))
}
fn get_all(rt: &mut Runtime, args: &Args) -> Result {
    let data = this_params(rt, args)?;
    need(rt, args, 1, "\"name\"")?;
    let name = text(rt, args.get(0))?;
    let mut out = opon_vm::List::new(rt);
    for (_, value) in data.pairs.iter().filter(|p| p.0 == name) {
        let value = rt.string_value(value);
        out.push(rt, value);
    }
    Ok(out.into_array(rt).into())
}
fn has(rt: &mut Runtime, args: &Args) -> Result {
    let data = this_params(rt, args)?;
    need(rt, args, 1, "\"name\"")?;
    let name = text(rt, args.get(0))?;
    let value = match args.get(1) {
        Value::UNDEFINED => None,
        value => Some(text(rt, value)?),
    };
    let found = data
        .pairs
        .iter()
        .any(|p| p.0 == name && value.as_ref().is_none_or(|v| *v == p.1));
    Ok(found.into())
}
fn set(rt: &mut Runtime, args: &Args) -> Result {
    let mut data = this_params(rt, args)?;
    need(rt, args, 2, "\"name\" and \"value\"")?;
    let (name, value) = (text(rt, args.get(0))?, text(rt, args.get(1))?);
    match data.pairs.iter().position(|p| p.0 == name) {
        Some(first) => {
            data.pairs[first].1 = value;
            let mut i = 0;
            data.pairs.retain(|p| {
                i += 1;
                p.0 != name || i == first + 1
            });
        }
        None => data.pairs.push((name, value)),
    }
    update(data);
    Ok(Value::UNDEFINED)
}
fn sort(rt: &mut Runtime, args: &Args) -> Result {
    let mut data = this_params(rt, args)?;
    // By UTF-16 units, as strings compare in JavaScript.
    data.pairs
        .sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    update(data);
    Ok(Value::UNDEFINED)
}
fn to_string(rt: &mut Runtime, args: &Args) -> Result {
    let text = write_form(&this_params(rt, args)?.pairs);
    Ok(rt.string_value(&text))
}

fn for_each(rt: &mut Runtime, args: &Args) -> Result {
    let data = this_params(rt, args)?;
    let callback = args.get(0);
    if !is_callable(callback) {
        return rt.throw_type("The \"callback\" argument must be of type function.");
    }
    let mut i = 0;
    while let Some((name, value)) = data.pairs.get(i).cloned() {
        let (name, value) = (rt.string_value(&name), rt.string_value(&value));
        rt.call(callback, args.get(1), &[value, name, args.this])?;
        i += 1;
    }
    Ok(Value::UNDEFINED)
}

const KEYS: i32 = 0;
const VALUES: i32 = 1;
const ENTRIES: i32 = 2;

struct ParamsIterator {
    target: Value,
    next: usize,
    kind: i32,
}
impl NativeData for ParamsIterator {
    const KIND: Kind = Kind::Iterator;
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.target);
    }
}

fn new_iterator(rt: &mut Runtime, args: &Args, kind: i32) -> Result {
    this_params(rt, args)?;
    let proto = prototype::<class::UrlSearchParamsIterator>(rt, |rt, proto| {
        let parent = rt.intrinsic(Intrinsic::IteratorPrototype);
        rt.set_proto_unchecked(proto, Some(parent));
        rt.define_methods(proto, &[("next", 0, iterator_next)]);
        rt.define_tag(proto, "URLSearchParams Iterator");
    });
    let data = ParamsIterator {
        target: args.this,
        next: 0,
        kind,
    };
    Ok(rt.new_native(Some(proto), data).into())
}

fn iterator_next(rt: &mut Runtime, args: &Args) -> Result {
    let Some(mut data) = args
        .this
        .as_object()
        .and_then(|o| o.data::<ParamsIterator>())
    else {
        return rt.throw_type("Value of \"this\" must be of type URLSearchParamsIterator");
    };
    let params = data
        .target
        .as_object()
        .and_then(|o| o.data::<Params>())
        .expect("checked before");
    let Some((name, value)) = params.pairs.get(data.next).cloned() else {
        return Ok(rt.iter_result(Value::UNDEFINED, true).into());
    };
    data.next += 1;
    let result = match data.kind {
        KEYS => rt.string_value(&name),
        VALUES => rt.string_value(&value),
        _ => {
            let pair = [rt.string_value(&name), rt.string_value(&value)];
            rt.new_array_from(&pair).into()
        }
    };
    Ok(rt.iter_result(result, false).into())
}
