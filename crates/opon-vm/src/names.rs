//! Property keys and symbols the runtime itself uses.

use crate::heap::Marker;
use crate::runtime::Runtime;
use crate::symbol::{PropertyKey, Symbol};

macro_rules! names {
    ($($field:ident = $text:expr,)*) => {
        /// Interned names. Add a line when Rust code needs a key repeatedly;
        /// one-off names go through `Runtime::key`.
        pub struct Names { $(pub $field: PropertyKey,)* }
        impl Names {
            pub(crate) fn new(rt: &mut Runtime) -> Names {
                Names { $($field: rt.key($text),)* }
            }
            pub(crate) fn unset() -> Names {
                Names { $($field: PropertyKey::NONE,)* }
            }
            pub(crate) fn trace(&self, marker: &mut Marker) {
                $(if let Some(cell) = self.$field.cell() { marker.mark(cell); })*
            }
        }
    };
}

names! {
    length = "length", name = "name", prototype = "prototype", constructor = "constructor",
    message = "message", stack = "stack", cause = "cause", errors = "errors", error = "error",
    suppressed = "suppressed", value = "value", done = "done", next = "next",
    return_ = "return", throw = "throw", get = "get", set = "set", writable = "writable",
    enumerable = "enumerable", configurable = "configurable", to_string = "toString",
    value_of = "valueOf", to_json = "toJSON", then = "then", resolve = "resolve", index = "index",
    input = "input", groups = "groups", indices = "indices", last_index = "lastIndex",
    exec = "exec", flags = "flags", source = "source", raw = "raw", callee = "callee",
    caller = "caller", arguments = "arguments", proto = "__proto__", default = "default",
    eval = "eval", undefined = "undefined", object = "object", function = "function",
    number = "number", string = "string", boolean = "boolean", symbol = "symbol",
    bigint = "bigint", null = "null", true_ = "true", false_ = "false", nan = "NaN",
    infinity = "Infinity", has = "has", add = "add", delete = "delete", keys = "keys",
    size = "size", join = "join", empty = "", with = "with", type_ = "type", async_ = "async",
    apply = "apply", construct = "construct", define_property = "defineProperty",
    delete_property = "deleteProperty", get_own_property_descriptor = "getOwnPropertyDescriptor",
    get_prototype_of = "getPrototypeOf", is_extensible = "isExtensible", own_keys = "ownKeys",
    prevent_extensions = "preventExtensions", set_prototype_of = "setPrototypeOf",
    object_tag = "[object Object]", array_tag = "[object Array]",
    function_tag = "[object Function]",
}

macro_rules! symbols {
    ($($field:ident = $text:expr,)*) => {
        pub struct Symbols {
            $(pub $field: Symbol,)*
            /// Private: where constructors keep what instances need.
            pub(crate) class_data: Symbol,
        }
        impl Symbols {
            pub(crate) fn new(rt: &mut Runtime) -> Symbols {
                Symbols { $($field: {
                    let description = rt.intern_str($text);
                    rt.new_symbol(Some(description), 0)
                },)*
                class_data: rt.new_symbol(None, crate::symbol::sym_flag::PRIVATE) }
            }
            pub(crate) fn trace(&self, marker: &mut Marker) {
                $(marker.value(self.$field.into());)*
                marker.value(self.class_data.into());
            }
            /// Name on the `Symbol` constructor, and the symbol.
            pub fn all(&self) -> Vec<(&'static str, Symbol)> {
                vec![$(($text.split_at(7).1, self.$field),)*]
            }
        }
    };
}

symbols! {
    async_dispose = "Symbol.asyncDispose", async_iterator = "Symbol.asyncIterator",
    dispose = "Symbol.dispose", has_instance = "Symbol.hasInstance",
    is_concat_spreadable = "Symbol.isConcatSpreadable", iterator = "Symbol.iterator",
    match_ = "Symbol.match", match_all = "Symbol.matchAll", replace = "Symbol.replace",
    search = "Symbol.search", species = "Symbol.species", split = "Symbol.split",
    to_primitive = "Symbol.toPrimitive", to_string_tag = "Symbol.toStringTag",
    unscopables = "Symbol.unscopables",
}
