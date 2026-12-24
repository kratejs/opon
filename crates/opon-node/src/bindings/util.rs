//! `util`: looks inside of values.

use crate::env::env;
use crate::support::{
    Binding, bool_arg, constructor_name, int_arg, methods, number_arg, numbers, object_arg, set,
    set_string, string_arg, symbol_key,
};
use opon_vm::builtins::collections;
use opon_vm::cell::Kind;
use opon_vm::promise::{PromiseData, PromiseState};
use opon_vm::props::KeyFilter;
use opon_vm::shape::attr;
use opon_vm::typed_array::{SharedBufferData, Storage};
use opon_vm::{Args, Object, Result, Runtime, Value, proxy};
use std::sync::Arc;

pub static BINDING: Binding = Binding { name: "util", init };

fn init(rt: &mut Runtime, target: Object) -> Result<()> {
    methods(
        rt,
        target,
        &[
            ("getSharedArrayBufferGrowable", |_, args| {
                let data = args
                    .this
                    .as_object()
                    .and_then(|o| o.data::<SharedBufferData>());
                Ok(data.is_some_and(|d| d.growable).into())
            }),
            ("isInsideNodeModules", is_inside_node_modules),
            ("defineLazyProperties", define_lazy_properties),
            ("getPromiseDetails", |rt, args| {
                let Some(data) = args
                    .get(0)
                    .as_object()
                    .and_then(|o| o.data::<PromiseData>())
                else {
                    return Ok(Value::UNDEFINED);
                };
                let details: &[Value] = match data.state {
                    PromiseState::Pending => &[Value::int(0)],
                    PromiseState::Fulfilled => &[Value::int(1), data.value],
                    PromiseState::Rejected => &[Value::int(2), data.value],
                };
                Ok(rt.new_array_from(details).into())
            }),
            ("getProxyDetails", |rt, args| {
                let Some(o) = args.get(0).as_object().filter(|o| is_proxy(*o)) else {
                    return Ok(Value::UNDEFINED);
                };
                let null = |o: Option<Object>| o.map_or(Value::NULL, Value::from);
                let target = null(proxy::target(o));
                if args.len() > 1 && !bool_arg(args, 1) {
                    return Ok(target);
                }
                Ok(rt.new_array_from(&[target, null(proxy::handler(o))]).into())
            }),
            ("getCallerLocation", |rt, _| {
                let Some(call) = rt.call_stack(2).get(1).copied() else {
                    return Ok(Value::UNDEFINED);
                };
                let (line, column) = call.frame.code.position(call.frame.pc as usize);
                let name = call.frame.code.unit.source.name.clone();
                let name = rt.string_value(&name);
                Ok(rt
                    .new_array_from(&[line.into(), column.into(), name])
                    .into())
            }),
            ("previewEntries", preview_entries),
            ("getOwnNonIndexProperties", own_non_index_properties),
            ("getConstructorName", |rt, args| {
                let o = object_arg(rt, args, 0)?;
                let name = constructor_name(rt, o);
                Ok(rt.string_value(&name))
            }),
            ("getExternalValue", |rt, args| {
                let o = object_arg(rt, args, 0)?;
                Ok(opon_vm::bigint::from_u64(rt, o.addr()))
            }),
            ("getCallSites", get_call_sites),
            ("sleep", |_, args| {
                let ms = number_arg(args, 0).max(0.0) as u64;
                std::thread::sleep(std::time::Duration::from_millis(ms));
                Ok(Value::UNDEFINED)
            }),
            ("parseEnv", |rt, args| {
                let text = string_arg(rt, args, 0)?;
                let object = rt.new_object();
                for (name, value) in crate::dotenv::parse(&text) {
                    set_string(rt, object, &name, &value);
                }
                Ok(object.into())
            }),
            ("arrayBufferViewHasBuffer", |_, _| Ok(true.into())),
            ("constructSharedArrayBuffer", |rt, args| {
                let length = number_arg(args, 0) as usize;
                let capacity = if args.len() > 1 {
                    number_arg(args, 1) as usize
                } else {
                    length
                };
                match Storage::new(length, capacity.max(length)) {
                    Some(storage) => Ok(rt
                        .new_shared_buffer(Arc::new(storage), args.len() > 1)
                        .into()),
                    None => rt.throw_range("Array buffer allocation failed"),
                }
            }),
            ("markPromiseAsHandled", |rt, args| {
                if let Some(promise) = args
                    .get(0)
                    .as_object()
                    .filter(|o| o.kind() == Kind::Promise)
                {
                    rt.promise_handled(promise);
                }
                Ok(Value::UNDEFINED)
            }),
            ("guessHandleType", |_, args| {
                Ok(guess_handle_type(int_arg(args, 0)).into())
            }),
            ("isArrayBufferView", |_, args| {
                let kind = args.get(0).kind();
                Ok(matches!(kind, Some(Kind::TypedArray | Kind::DataView)).into())
            }),
        ],
    );
    let constants = numbers(rt, crate::tables::UTIL);
    set(rt, target, "constants", constants.into());
    let symbols = rt.new_object_with_proto(None);
    let environment = env(rt);
    for &(name, symbol) in &environment.private_symbols {
        set(rt, symbols, name, symbol.into());
    }
    set(rt, target, "privateSymbols", symbols.into());
    let toggle = crate::support::Shared::uint32(rt, 1);
    toggle.set(0, 1);
    set(rt, target, "shouldAbortOnUncaughtToggle", toggle.array);
    Ok(())
}

pub fn is_proxy(o: Object) -> bool {
    matches!(o.kind(), Kind::Proxy | Kind::CallableProxy)
}

/// Whether the caller's caller, past the library itself, is in a package.
fn is_inside_node_modules(rt: &mut Runtime, args: &Args) -> Result {
    let limit = if args.get(0).is_number() {
        number_arg(args, 0) as usize
    } else {
        10
    };
    for call in rt.call_stack(limit) {
        let name = &call.frame.code.unit.source.name;
        if name.is_empty() || name.starts_with("node:") {
            continue;
        }
        let inside = name.contains("/node_modules/") || name.contains("\\node_modules\\");
        return Ok(inside.into());
    }
    Ok(false.into())
}

/// (target, id, keys, enumerable): properties that load a module of the
/// library when they are first read.
fn define_lazy_properties(rt: &mut Runtime, args: &Args) -> Result {
    let target = object_arg(rt, args, 0)?;
    let keys = rt.list_from_array_like(args.get(2))?;
    let enumerable = args.len() < 4 || bool_arg(args, 3);
    let attrs = if enumerable { attr::ALL } else { attr::HIDDEN };
    for &key in keys.iter() {
        let property = rt.to_property_key(key)?;
        let data = rt.new_array_from(&[args.get(1), key]);
        rt.define_lazy_with(target, property, attrs, load_property, data.into());
    }
    Ok(Value::UNDEFINED)
}
fn load_property(rt: &mut Runtime, data: Value) -> Value {
    let data = data.as_object().expect("made above");
    let [id, key] = [0, 1].map(|i| data.dense(i).expect("two elements"));
    let require = env(rt).require;
    let result = (|| {
        let module = rt.call(require, Value::UNDEFINED, &[id])?;
        let key = rt.to_property_key(key)?;
        rt.get_v(module, key)
    })();
    match result {
        Ok(value) => value,
        Err(_) => {
            crate::errors::report_uncaught(rt);
            Value::UNDEFINED
        }
    }
}

/// `previewEntries(object[, isIterator])`: with the second argument also
/// whether the entries are keys and values in turn.
fn preview_entries(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.get(0).as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let (entries, are_pairs) = match collections::remaining(rt, o) {
        Some(found) => found,
        None => match collections::contents(rt, o)
            .or_else(|| opon_vm::builtins::weak::contents(rt, o))
        {
            Some(list) => (list, matches!(o.kind(), Kind::Map | Kind::WeakMap)),
            None => return Ok(Value::UNDEFINED),
        },
    };
    let entries = entries.into_array(rt);
    if args.len() < 2 {
        return Ok(entries.into());
    }
    Ok(rt
        .new_array_from(&[entries.into(), are_pairs.into()])
        .into())
}

/// (object, filter), where the filter is `ALL_PROPERTIES` or `ONLY_ENUMERABLE`.
fn own_non_index_properties(rt: &mut Runtime, args: &Args) -> Result {
    let Some(o) = args.get(0).as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let only_enumerable = int_arg(args, 1) & 2 != 0;
    let out = rt.new_array();
    // Without asking for the indexes of large arrays, which come first.
    let is_plain = matches!(o.kind(), Kind::Array | Kind::TypedArray) && !o.is_sparse();
    if is_plain {
        for key in rt.ordinary_keys(o) {
            let Some(property) = rt.ordinary_property(o, key) else {
                continue;
            };
            if !key.is_private() && (!only_enumerable || property.is_enumerable()) {
                let key = key.to_value(rt);
                crate::support::push(rt, out, key);
            }
        }
        if !only_enumerable && o.kind() == Kind::Array {
            // `length` is no stored property.
            let rest: Vec<Value> = out.elements().to_vec();
            let length = rt.string_value("length");
            let all: Vec<Value> = std::iter::once(length).chain(rest).collect();
            return Ok(rt.new_array_from(&all).into());
        }
        return Ok(out.into());
    }
    let keys = rt.own_keys(o, KeyFilter::All)?;
    for &key in keys.iter() {
        let property = rt.to_property_key(key)?;
        if property.is_index() {
            continue;
        }
        let wanted = !only_enumerable
            || rt
                .get_own_property(o, property)?
                .is_some_and(|p| p.is_enumerable());
        if wanted {
            crate::support::push(rt, out, key);
        }
    }
    Ok(out.into())
}

fn get_call_sites(rt: &mut Runtime, args: &Args) -> Result {
    let limit = number_arg(args, 0) as usize;
    let sites = rt.new_array();
    // The first is the function of the library that asks.
    for call in rt.call_stack(limit + 1).into_iter().skip(1) {
        let site = rt.new_object_with_proto(None);
        let code = call.frame.code;
        let name = if code.is_top_level() {
            rt.empty_string()
        } else {
            rt.code_name(code)
        };
        set(rt, site, "functionName", name.into());
        // Every source has a number of its own: that of its name will do.
        let source = code.unit.source.clone();
        set_string(
            rt,
            site,
            "scriptId",
            &(std::rc::Rc::as_ptr(&source) as usize >> 4).to_string(),
        );
        set_string(rt, site, "scriptName", &source.name);
        let (line, column) = code.position(call.frame.pc as usize);
        set(rt, site, "lineNumber", line.into());
        set(rt, site, "columnNumber", column.into());
        set(rt, site, "column", column.into());
        crate::support::push(rt, sites, site.into());
    }
    Ok(sites.into())
}

/// TCP, TTY, UDP, FILE, PIPE and UNKNOWN, from 0 on.
pub fn guess_handle_type(fd: i32) -> i32 {
    // SAFETY: plain queries about a number, with room for the answers.
    unsafe {
        if fd < 0 {
            return 5;
        }
        if libc::isatty(fd) == 1 {
            return 1;
        }
        let mut stat: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut stat) != 0 {
            return 5;
        }
        match stat.st_mode & libc::S_IFMT {
            libc::S_IFREG | libc::S_IFCHR => 3,
            libc::S_IFIFO => 4,
            libc::S_IFSOCK => {
                let option = |name| {
                    let (mut value, mut length) = (0i32, size_of::<i32>() as u32);
                    libc::getsockopt(
                        fd,
                        libc::SOL_SOCKET,
                        name,
                        (&raw mut value).cast(),
                        &mut length,
                    );
                    value
                };
                let mut address: libc::sockaddr_storage = std::mem::zeroed();
                let mut length = size_of::<libc::sockaddr_storage>() as u32;
                libc::getsockname(fd, (&raw mut address).cast(), &mut length);
                let is_inet = matches!(address.ss_family as i32, libc::AF_INET | libc::AF_INET6);
                match option(libc::SO_TYPE) {
                    libc::SOCK_STREAM if is_inet => 0,
                    libc::SOCK_STREAM if address.ss_family as i32 == libc::AF_UNIX => 4,
                    libc::SOCK_DGRAM if is_inet => 2,
                    _ => 5,
                }
            }
            _ => 5,
        }
    }
}

/// A private symbol of the environment, as a property key.
pub fn private_key(rt: &Runtime, name: &str) -> opon_vm::symbol::PropertyKey {
    symbol_key(env(rt).private(name))
}
