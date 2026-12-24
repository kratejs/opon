//! `DOMException`.

use crate::host::{class, host, prototype};
use opon_vm::cell::flag;
use opon_vm::error::ErrorData;
use opon_vm::object::Object;
use opon_vm::realm::Intrinsic;
use opon_vm::shape::attr;
use opon_vm::symbol::PropertyKey;
use opon_vm::{Args, Result, Runtime, Value};

/// Names with a number, in the order of the numbers from 1. Empty ones are no
/// longer in use.
const CODES: [(&str, &str); 25] = [
    ("IndexSizeError", "INDEX_SIZE_ERR"),
    ("", "DOMSTRING_SIZE_ERR"),
    ("HierarchyRequestError", "HIERARCHY_REQUEST_ERR"),
    ("WrongDocumentError", "WRONG_DOCUMENT_ERR"),
    ("InvalidCharacterError", "INVALID_CHARACTER_ERR"),
    ("", "NO_DATA_ALLOWED_ERR"),
    ("NoModificationAllowedError", "NO_MODIFICATION_ALLOWED_ERR"),
    ("NotFoundError", "NOT_FOUND_ERR"),
    ("NotSupportedError", "NOT_SUPPORTED_ERR"),
    ("InUseAttributeError", "INUSE_ATTRIBUTE_ERR"),
    ("InvalidStateError", "INVALID_STATE_ERR"),
    ("SyntaxError", "SYNTAX_ERR"),
    ("InvalidModificationError", "INVALID_MODIFICATION_ERR"),
    ("NamespaceError", "NAMESPACE_ERR"),
    ("InvalidAccessError", "INVALID_ACCESS_ERR"),
    ("", "VALIDATION_ERR"),
    ("TypeMismatchError", "TYPE_MISMATCH_ERR"),
    ("SecurityError", "SECURITY_ERR"),
    ("NetworkError", "NETWORK_ERR"),
    ("AbortError", "ABORT_ERR"),
    ("URLMismatchError", "URL_MISMATCH_ERR"),
    ("QuotaExceededError", "QUOTA_EXCEEDED_ERR"),
    ("TimeoutError", "TIMEOUT_ERR"),
    ("InvalidNodeTypeError", "INVALID_NODE_TYPE_ERR"),
    ("DataCloneError", "DATA_CLONE_ERR"),
];

const NAME: i32 = 0;
const MESSAGE: i32 = 1;

pub fn constructor(rt: &mut Runtime) -> Value {
    let proto = prototype::<class::DomException>(rt, init);
    let key = rt.names.constructor;
    rt.get(proto, key).expect("a data property")
}

fn init(rt: &mut Runtime, proto: Object) {
    let parent = rt.intrinsic(Intrinsic::ErrorPrototype);
    rt.set_proto_unchecked(proto, Some(parent));
    let ctor = rt.new_constructor("DOMException", 0, construct, proto);
    ctor.set_flag(flag::CONSTRUCTOR);
    for (name, magic) in [("name", NAME), ("message", MESSAGE)] {
        getter(rt, proto, name, get_text, magic);
    }
    getter(rt, proto, "code", get_code, 0);
    for (i, (_, constant)) in CODES.iter().enumerate() {
        for o in [ctor, proto] {
            rt.define_builtin(o, constant, (i as i32 + 1).into(), attr::ENUMERABLE);
        }
    }
    rt.define_tag(proto, "DOMException");
}

fn getter(rt: &mut Runtime, proto: Object, name: &str, f: opon_vm::function::NativeFn, magic: i32) {
    let key = rt.key(name);
    rt.define_accessor(proto, key, Some(f), None, magic);
    let property = rt
        .get_own_property(proto, key)
        .ok()
        .flatten()
        .expect("just defined");
    let attrs = attr::ACCESSOR | attr::CONFIGURABLE | attr::ENUMERABLE;
    rt.put_own(proto, key, property.value, attrs);
}

/// Where an exception keeps its message and name: under private symbols, which
/// nobody can see.
fn private_key(rt: &mut Runtime, which: i32) -> PropertyKey {
    let known = host(rt).dom_exception_symbols;
    let symbols = match known {
        Some(symbols) => symbols,
        None => {
            let mut new = || Value::from(rt.new_symbol(None, opon_vm::symbol::sym_flag::PRIVATE));
            let symbols = [new(), new()];
            host(rt).dom_exception_symbols = Some(symbols);
            symbols
        }
    };
    PropertyKey::symbol(
        symbols[which as usize]
            .as_symbol()
            .expect("only symbols are stored"),
    )
}

/// Makes a `DOMException`.
pub fn new(rt: &mut Runtime, name: &str, message: &str) -> Object {
    let proto = prototype::<class::DomException>(rt, init);
    let (name, message) = (rt.string_value(name), rt.string_value(message));
    make(rt, proto, name, message)
}

fn make(rt: &mut Runtime, proto: Object, name: Value, message: Value) -> Object {
    let error = rt.new_error_object(Some(proto));
    for (which, value) in [(NAME, name), (MESSAGE, message)] {
        let key = private_key(rt, which);
        rt.add_slot(error, key, value, attr::NONE);
    }
    let [name, message] =
        [name, message].map(|v| v.as_string().expect("both are strings").to_rust_string());
    let mut data = error.data::<ErrorData>().expect("just made");
    let stack = rt.stack_text(proto, None, &data.frames);
    let calls = stack.find("\n    at").map_or("", |at| &stack[at..]);
    let head = if message.is_empty() {
        name
    } else {
        format!("{name}: {message}")
    };
    let stack = rt.string_value(&(head + calls));
    data.text = Some(stack);
    rt.add_slot(error, rt.names.stack, stack, attr::HIDDEN);
    error
}

pub fn throw<T>(rt: &mut Runtime, name: &str, message: &str) -> Result<T> {
    let error = new(rt, name, message);
    rt.throw(error.into())
}

fn construct(rt: &mut Runtime, args: &Args) -> Result {
    rt.require_new(args, "DOMException")?;
    let message = match args.get(0) {
        Value::UNDEFINED => rt.empty_string(),
        value => rt.to_string(value)?,
    };
    // Node takes an object with a name and a cause, too.
    let options = args.get(1).as_object();
    let name = match options {
        Some(options) => rt.get_str(options, "name")?,
        None => args.get(1),
    };
    let name = match name {
        Value::UNDEFINED => rt.new_string("Error"),
        value => rt.to_string(value)?,
    };
    let default = prototype::<class::DomException>(rt, init);
    let key = rt.names.prototype;
    let proto = match args.new_target.as_object() {
        Some(target) => rt.get(target, key)?.as_object().unwrap_or(default),
        None => default,
    };
    let error = make(rt, proto, name.into(), message.into());
    if let Some(options) = options
        && rt.has_property(options, rt.names.cause)?
    {
        let cause = rt.get(options, rt.names.cause)?;
        rt.add_slot(error, rt.names.cause, cause, attr::HIDDEN);
    }
    Ok(error.into())
}

fn own_text(rt: &mut Runtime, args: &Args, which: i32) -> Result {
    let key = private_key(rt, which);
    if let Some(o) = args.this.as_object()
        && let Some((slot, _)) = o.shape(rt).lookup(key)
    {
        return Ok(o.slot(o.shape(rt), slot));
    }
    rt.throw_type("Value of \"this\" must be of type DOMException")
}

fn get_text(rt: &mut Runtime, args: &Args) -> Result {
    own_text(rt, args, args.magic())
}

fn get_code(rt: &mut Runtime, args: &Args) -> Result {
    let name = own_text(rt, args, NAME)?
        .as_string()
        .expect("a string")
        .to_rust_string();
    let code = CODES
        .iter()
        .position(|c| !c.0.is_empty() && c.0 == name)
        .map_or(0, |i| i as i32 + 1);
    Ok(code.into())
}
