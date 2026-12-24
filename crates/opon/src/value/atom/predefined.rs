use opon_vm::{PropertyKey, Runtime, string::Text};

/// A collection of atoms which are predefined in QuickJS.
///
/// Using these over [`Atom::from_str`](crate::Atom::from_str) saves the check of what kind of name it is.
#[derive(Clone, Copy, Eq, PartialEq, Hash, Debug)]
#[repr(u32)]
#[allow(clippy::unnecessary_cast)]
pub enum PredefinedAtom {
    /// "null"
    Null, // must be first
    /// "false"
    False,
    /// "true"
    True,
    /// "if"
    If,
    /// "else"
    Else,
    /// "return"
    Return,
    /// "var"
    Var,
    /// "this"
    This,
    /// "delete"
    Delete,
    /// "void"
    Void,
    /// "typeof"
    Typeof,
    /// "new"
    New,
    /// "in"
    In,
    /// "instanceof"
    Instanceof,
    /// "do"
    Do,
    /// "while"
    While,
    /// "for"
    For,
    /// "break"
    Break,
    /// "continue"
    Continue,
    /// "switch"
    Switch,
    /// "case"
    Case,
    /// "default"
    Default,
    /// "throw"
    Throw,
    /// "try"
    Try,
    /// "catch"
    Catch,
    /// "finally"
    Finally,
    /// "function"
    FunctionKw,
    /// "debugger"
    Debugger,
    /// "with"
    With,
    /// "class"
    Class,
    /// "const"
    Const,
    /// "enum"
    Enum,
    /// "export"
    Export,
    /// "extends"
    Extends,
    /// "import"
    Import,
    /// "super"
    Super,
    /// "implements"
    Implements,
    /// "interface"
    Interface,
    /// "let"
    Let,
    /// "package"
    Package,
    /// "private"
    Private,
    /// "protected"
    Protected,
    /// "public"
    Public,
    /// "static"
    Static,
    /// "yield"
    Yield,
    /// "await"
    Await,

    /// ""
    Empty,
    /// "length"
    Length,
    /// "message"
    Message,
    /// "errors"
    Errors,
    /// "stack"
    Stack,
    /// "name"
    Name,
    /// "toString"
    ToString,
    /// "toLocaleString"
    ToLocaleString,
    /// "valueOf"
    ValueOf,
    /// "eval"
    Eval,
    /// "prototype"
    Prototype,
    /// "constructor"
    Constructor,
    /// "configurable"
    Configurable,
    /// "writable"
    Writable,
    /// "enumerable"
    Enumerable,
    /// "value"
    Value,
    /// "get"
    Getter,
    /// "set"
    Setter,
    /// "of"
    Of,
    /// "__proto__"
    UnderscoreProto,
    /// "undefined"
    Undefined,
    /// "number"
    NumberLower,
    /// "boolean"
    BooleanLower,
    /// "string"
    StringLower,
    /// "object"
    ObjectLower,
    /// "symbol"
    SymbolLower,
    /// "integer"
    Integer,
    /// "unknown"
    Unknown,
    /// "arguments"
    ArgumentsLower,
    /// "callee"
    Callee,
    /// "caller"
    Caller,
    /// "lastIndex"
    LastIndex,
    /// "target"
    Target,
    /// "index"
    Index,
    /// "input"
    Input,
    /// "defineProperties"
    DefineProperties,
    /// "apply"
    Apply,
    /// "join"
    Join,
    /// "split"
    Split,
    /// "construct"
    Construct,
    /// "getPrototypeOf"
    GetPrototypeOf,
    /// "setPrototypeOf"
    SetPrototypeOf,
    /// "isExtensible"
    IsExtensible,
    /// "preventExtensions"
    PreventExtensions,
    /// "has"
    Has,
    /// "deleteProperty"
    DeleteProperty,
    /// "defineProperty"
    DefineProperty,
    /// "getOwnPropertyDescriptor"
    GetOwnPropertyDescriptor,
    /// "ownKeys"
    OwnKeys,
    /// "add"
    Add,
    /// "done"
    Done,
    /// "next"
    Next,
    /// "values"
    Values,
    /// "source"
    Source,
    /// "flags"
    Flags,
    /// "global"
    Global,
    /// "unicode"
    Unicode,
    /// "raw"
    Raw,
    /// "new.target"
    NewTarget,
    /// "this.active_func"
    ThisActiveFunc,
    /// "\<home_object\>"
    HomeObject,
    /// "\<computed_field\>"
    ComputedField,
    /// "\<static_computed_field\>"
    StaticComputedField, // must come after computed_fields
    /// "\<class_fields_init\>"
    ClassFieldsInit,
    /// "\<brand\>"
    Brand,
    /// "#constructor"
    HashConstructor,
    /// "as"
    As,
    /// "from"
    From,
    /// "meta"
    Meta,
    /// "*default*"
    StarDefault,
    /// "*"
    Star,
    /// "Module"
    Module,
    /// "then"
    Then,
    /// "resolve"
    Resolve,
    /// "reject"
    Reject,
    /// "promise"
    PromiseLower,
    /// "proxy"
    ProxyLower,
    /// "revoke"
    Revoke,
    /// "async"
    Async,
    /// "exec"
    Exec,
    /// "groups"
    Groups,
    /// "status"
    Status,
    /// "reason"
    Reason,
    /// "globalThis"
    GlobalThis,
    /// "bigint"
    Bigint,
    /// "toJSON"
    ToJSON,
    /// "toJSON"
    MaxByteLength,
    /// "Object"
    Object,
    /// "Array"
    Array,
    /// "Error"
    Error,
    /// "Number"
    Number,
    /// "String"
    String,
    /// "Boolean"
    Boolean,
    /// "Symbol"
    Symbol,
    /// "Arguments"
    Arguments,
    /// "Math"
    Math,
    /// "JSON"
    JSON,
    /// "Date"
    Date,
    /// "Function"
    Function,
    /// "GeneratorFunction"
    GeneratorFunction,
    /// "ForInIterator"
    ForInIterator,
    /// "Iterator"
    Iterator,
    /// "RegExp"
    RegExp,
    /// "ArrayBuffer"
    ArrayBuffer,
    /// "SharedArrayBuffer"
    SharedArrayBuffer,
    /// "Uint8ClampedArray"
    Uint8ClampedArray,
    /// "Int8Array"
    Int8Array,
    /// "Uint8Array"
    Uint8Array,
    /// "Int16Array"
    Int16Array,
    /// "Uint16Array"
    Uint16Array,
    /// "Int32Array"
    Int32Array,
    /// "Uint32Array"
    Uint32Array,
    /// "BigInt64Array"
    BigInt64Array,
    /// "BigUint64Array"
    BigUint64Array,
    /// "Float16Array"
    #[cfg(feature = "half")]
    Float16Array,
    /// "Float32Array"
    Float32Array,
    /// "Float64Array"
    Float64Array,
    /// "DataView"
    DataView,
    /// "BigInt"
    BigInt,
    /// "Map"
    Map,
    /// "Set"
    Set,
    /// "WeakMap"
    WeakMap,
    /// "WeakSet"
    WeakSet,
    /// "Map Iterator"
    MapIterator,
    /// "Set Iterator"
    SetIterator,
    /// "Array Iterator"
    ArrayIterator,
    /// "String Iterator"
    StringIterator,
    /// "RegExp String Iterator"
    RegExpStringIterator,
    /// "Generator"
    Generator,
    /// "Proxy"
    Proxy,
    /// "Promise"
    Promise,
    /// "PromiseResolveFunction"
    PromiseResolveFunction,
    /// "PromiseRejectFunction"
    PromiseRejectFunction,
    /// "AsyncFunction"
    AsyncFunction,
    /// "AsyncFunctionResolve"
    AsyncFunctionResolve,
    /// "AsyncFunctionReject"
    AsyncFunctionReject,
    /// "AsyncGeneratorFunction"
    AsyncGeneratorFunction,
    /// "AsyncGenerator"
    AsyncGenerator,
    /// "EvalError"
    EvalError,
    /// "RangeError"
    RangeError,
    /// "ReferenceError"
    ReferenceError,
    /// "SyntaxError"
    SyntaxError,
    /// "TypeError"
    TypeError,
    /// "URIError"
    URIError,
    /// "InternalError"
    InternalError,
    /// "DOMException"
    DOMException,
    /// "Symbol.asyncIterator"
    SymbolAsyncIterator,
    /// "Symbol.iterator"
    SymbolIterator,
    /// "Symbol.match"
    SymbolMatch,
    /// "Symbol.matchAll"
    SymbolMatchAll,
    /// "Symbol.replace"
    SymbolReplace,
    /// "Symbol.search"
    SymbolSearch,
    /// "Symbol.split"
    SymbolSplit,
    /// "Symbol.toPrimitive"
    SymbolToPrimitive,
    /// "Symbol.toStringTag"
    SymbolToStringTag,
    /// "Symbol.isConcatSpreadable"
    SymbolIsConcatSpreadable,
    /// "Symbol.hasInstance"
    SymbolHasInstance,
    /// "Symbol.species"
    SymbolSpecies,
    /// "Symbol.unscopables"
    SymbolUnscopables,
}

impl PredefinedAtom {
    /// The property key.
    #[inline]
    pub(crate) fn key(self, rt: &mut Runtime) -> PropertyKey {
        use PredefinedAtom::*;
        let (names, symbols) = (&rt.names, &rt.symbols);
        match self {
            Length => names.length,
            Message => names.message,
            Name => names.name,
            Stack => names.stack,
            Prototype => names.prototype,
            Constructor => names.constructor,
            Value => names.value,
            Then => names.then,
            Next => names.next,
            Done => names.done,
            SymbolAsyncIterator => PropertyKey::symbol(symbols.async_iterator),
            SymbolIterator => PropertyKey::symbol(symbols.iterator),
            SymbolMatch => PropertyKey::symbol(symbols.match_),
            SymbolMatchAll => PropertyKey::symbol(symbols.match_all),
            SymbolReplace => PropertyKey::symbol(symbols.replace),
            SymbolSearch => PropertyKey::symbol(symbols.search),
            SymbolSplit => PropertyKey::symbol(symbols.split),
            SymbolToPrimitive => PropertyKey::symbol(symbols.to_primitive),
            SymbolToStringTag => PropertyKey::symbol(symbols.to_string_tag),
            SymbolIsConcatSpreadable => PropertyKey::symbol(symbols.is_concat_spreadable),
            SymbolHasInstance => PropertyKey::symbol(symbols.has_instance),
            SymbolSpecies => PropertyKey::symbol(symbols.species),
            SymbolUnscopables => PropertyKey::symbol(symbols.unscopables),
            _ => rt.text_key(Text::Latin1(self.to_str().as_bytes())),
        }
    }

    pub const fn is_symbol(self) -> bool {
        matches!(
            self,
            PredefinedAtom::SymbolAsyncIterator
                | PredefinedAtom::SymbolToPrimitive
                | PredefinedAtom::SymbolIterator
                | PredefinedAtom::SymbolMatch
                | PredefinedAtom::SymbolMatchAll
                | PredefinedAtom::SymbolReplace
                | PredefinedAtom::SymbolSearch
                | PredefinedAtom::SymbolSplit
                | PredefinedAtom::SymbolToStringTag
                | PredefinedAtom::SymbolIsConcatSpreadable
                | PredefinedAtom::SymbolHasInstance
                | PredefinedAtom::SymbolSpecies
                | PredefinedAtom::SymbolUnscopables
        )
    }

    pub const fn to_str(self) -> &'static str {
        match self {
            PredefinedAtom::Null => "null",
            PredefinedAtom::False => "false",
            PredefinedAtom::True => "true",
            PredefinedAtom::If => "if",
            PredefinedAtom::Else => "else",
            PredefinedAtom::Return => "return",
            PredefinedAtom::Var => "var",
            PredefinedAtom::This => "this",
            PredefinedAtom::Delete => "delete",
            PredefinedAtom::Void => "void",
            PredefinedAtom::Typeof => "typeof",
            PredefinedAtom::New => "new",
            PredefinedAtom::In => "in",
            PredefinedAtom::Instanceof => "instanceof",
            PredefinedAtom::Do => "do",
            PredefinedAtom::While => "while",
            PredefinedAtom::For => "for",
            PredefinedAtom::Break => "break",
            PredefinedAtom::Continue => "continue",
            PredefinedAtom::Switch => "switch",
            PredefinedAtom::Case => "case",
            PredefinedAtom::Default => "default",
            PredefinedAtom::Throw => "throw",
            PredefinedAtom::Try => "try",
            PredefinedAtom::Catch => "catch",
            PredefinedAtom::Finally => "finally",
            PredefinedAtom::FunctionKw => "function",
            PredefinedAtom::Debugger => "debugger",
            PredefinedAtom::With => "with",
            PredefinedAtom::Class => "class",
            PredefinedAtom::Const => "const",
            PredefinedAtom::Enum => "enum",
            PredefinedAtom::Export => "export",
            PredefinedAtom::Extends => "extends",
            PredefinedAtom::Import => "import",
            PredefinedAtom::Super => "super",
            PredefinedAtom::Implements => "implements",
            PredefinedAtom::Interface => "interface",
            PredefinedAtom::Let => "let",
            PredefinedAtom::Package => "package",
            PredefinedAtom::Private => "private",
            PredefinedAtom::Protected => "protected",
            PredefinedAtom::Public => "public",
            PredefinedAtom::Static => "static",
            PredefinedAtom::Yield => "yield",
            PredefinedAtom::Await => "await",
            PredefinedAtom::Empty => "",
            PredefinedAtom::Length => "length",
            PredefinedAtom::Message => "message",
            PredefinedAtom::Errors => "errors",
            PredefinedAtom::Stack => "stack",
            PredefinedAtom::Name => "name",
            PredefinedAtom::ToString => "toString",
            PredefinedAtom::ToLocaleString => "toLocaleString",
            PredefinedAtom::ValueOf => "valueOf",
            PredefinedAtom::Eval => "eval",
            PredefinedAtom::Prototype => "prototype",
            PredefinedAtom::Constructor => "constructor",
            PredefinedAtom::Configurable => "configurable",
            PredefinedAtom::Writable => "writable",
            PredefinedAtom::Enumerable => "enumerable",
            PredefinedAtom::Value => "value",
            PredefinedAtom::Getter => "get",
            PredefinedAtom::Setter => "set",
            PredefinedAtom::Of => "of",
            PredefinedAtom::UnderscoreProto => "__proto__",
            PredefinedAtom::Undefined => "undefined",
            PredefinedAtom::NumberLower => "number",
            PredefinedAtom::BooleanLower => "boolean",
            PredefinedAtom::StringLower => "string",
            PredefinedAtom::ObjectLower => "object",
            PredefinedAtom::SymbolLower => "symbol",
            PredefinedAtom::Integer => "integer",
            PredefinedAtom::Unknown => "unknown",
            PredefinedAtom::ArgumentsLower => "arguments",
            PredefinedAtom::Callee => "callee",
            PredefinedAtom::Caller => "caller",
            PredefinedAtom::LastIndex => "lastIndex",
            PredefinedAtom::Target => "target",
            PredefinedAtom::Index => "index",
            PredefinedAtom::Input => "input",
            PredefinedAtom::DefineProperties => "defineProperties",
            PredefinedAtom::Apply => "apply",
            PredefinedAtom::Join => "join",
            PredefinedAtom::Split => "split",
            PredefinedAtom::Construct => "construct",
            PredefinedAtom::GetPrototypeOf => "getPrototypeOf",
            PredefinedAtom::SetPrototypeOf => "setPrototypeOf",
            PredefinedAtom::IsExtensible => "isExtensible",
            PredefinedAtom::PreventExtensions => "preventExtensions",
            PredefinedAtom::Has => "has",
            PredefinedAtom::DeleteProperty => "deleteProperty",
            PredefinedAtom::DefineProperty => "defineProperty",
            PredefinedAtom::GetOwnPropertyDescriptor => "getOwnPropertyDescriptor",
            PredefinedAtom::OwnKeys => "ownKeys",
            PredefinedAtom::Add => "add",
            PredefinedAtom::Done => "done",
            PredefinedAtom::Next => "next",
            PredefinedAtom::Values => "values",
            PredefinedAtom::Source => "source",
            PredefinedAtom::Flags => "flags",
            PredefinedAtom::Global => "global",
            PredefinedAtom::Unicode => "unicode",
            PredefinedAtom::Raw => "raw",
            PredefinedAtom::NewTarget => "new.target",
            PredefinedAtom::ThisActiveFunc => "this.active_func",
            PredefinedAtom::HomeObject => "<home_object>",
            PredefinedAtom::ComputedField => "<computed_field>",
            PredefinedAtom::StaticComputedField => "<static_computed_field>",
            PredefinedAtom::ClassFieldsInit => "<class_fields_init>",
            PredefinedAtom::Brand => "<brand>",
            PredefinedAtom::HashConstructor => "#constructor",
            PredefinedAtom::As => "as",
            PredefinedAtom::From => "from",
            PredefinedAtom::Meta => "meta",
            PredefinedAtom::StarDefault => "*default*",
            PredefinedAtom::Star => "*",
            PredefinedAtom::Module => "Module",
            PredefinedAtom::Then => "then",
            PredefinedAtom::Resolve => "resolve",
            PredefinedAtom::Reject => "reject",
            PredefinedAtom::PromiseLower => "promise",
            PredefinedAtom::ProxyLower => "proxy",
            PredefinedAtom::Revoke => "revoke",
            PredefinedAtom::Async => "async",
            PredefinedAtom::Exec => "exec",
            PredefinedAtom::Groups => "groups",
            PredefinedAtom::Status => "status",
            PredefinedAtom::Reason => "reason",
            PredefinedAtom::GlobalThis => "globalThis",
            PredefinedAtom::Bigint => "bigint",
            PredefinedAtom::ToJSON => "toJSON",
            PredefinedAtom::MaxByteLength => "maxByteLength",
            PredefinedAtom::Object => "Object",
            PredefinedAtom::Array => "Array",
            PredefinedAtom::Error => "Error",
            PredefinedAtom::Number => "Number",
            PredefinedAtom::String => "String",
            PredefinedAtom::Boolean => "Boolean",
            PredefinedAtom::Symbol => "Symbol",
            PredefinedAtom::Arguments => "Arguments",
            PredefinedAtom::Math => "Math",
            PredefinedAtom::JSON => "JSON",
            PredefinedAtom::Date => "Date",
            PredefinedAtom::Function => "Function",
            PredefinedAtom::GeneratorFunction => "GeneratorFunction",
            PredefinedAtom::ForInIterator => "ForInIterator",
            PredefinedAtom::Iterator => "Iterator",
            PredefinedAtom::RegExp => "RegExp",
            PredefinedAtom::ArrayBuffer => "ArrayBuffer",
            PredefinedAtom::SharedArrayBuffer => "SharedArrayBuffer",
            PredefinedAtom::Uint8ClampedArray => "Uint8ClampedArray",
            PredefinedAtom::Int8Array => "Int8Array",
            PredefinedAtom::Uint8Array => "Uint8Array",
            PredefinedAtom::Int16Array => "Int16Array",
            PredefinedAtom::Uint16Array => "Uint16Array",
            PredefinedAtom::Int32Array => "Int32Array",
            PredefinedAtom::Uint32Array => "Uint32Array",
            PredefinedAtom::BigInt64Array => "BigInt64Array",
            PredefinedAtom::BigUint64Array => "BigUint64Array",
            #[cfg(feature = "half")]
            PredefinedAtom::Float16Array => "Float16Array",
            PredefinedAtom::Float32Array => "Float32Array",
            PredefinedAtom::Float64Array => "Float64Array",
            PredefinedAtom::DataView => "DataView",
            PredefinedAtom::BigInt => "BigInt",
            PredefinedAtom::Map => "Map",
            PredefinedAtom::Set => "Set",
            PredefinedAtom::WeakMap => "WeakMap",
            PredefinedAtom::WeakSet => "WeakSet",
            PredefinedAtom::MapIterator => "Map Iterator",
            PredefinedAtom::SetIterator => "Set Iterator",
            PredefinedAtom::ArrayIterator => "Array Iterator",
            PredefinedAtom::StringIterator => "String Iterator",
            PredefinedAtom::RegExpStringIterator => "RegExp String Iterator",
            PredefinedAtom::Generator => "Generator",
            PredefinedAtom::Proxy => "Proxy",
            PredefinedAtom::Promise => "Promise",
            PredefinedAtom::PromiseResolveFunction => "PromiseResolveFunction",
            PredefinedAtom::PromiseRejectFunction => "PromiseRejectFunction",
            PredefinedAtom::AsyncFunction => "AsyncFunction",
            PredefinedAtom::AsyncFunctionResolve => "AsyncFunctionResolve",
            PredefinedAtom::AsyncFunctionReject => "AsyncFunctionReject",
            PredefinedAtom::AsyncGeneratorFunction => "AsyncGeneratorFunction",
            PredefinedAtom::AsyncGenerator => "AsyncGenerator",
            PredefinedAtom::EvalError => "EvalError",
            PredefinedAtom::RangeError => "RangeError",
            PredefinedAtom::ReferenceError => "ReferenceError",
            PredefinedAtom::SyntaxError => "SyntaxError",
            PredefinedAtom::TypeError => "TypeError",
            PredefinedAtom::URIError => "URIError",
            PredefinedAtom::InternalError => "InternalError",
            PredefinedAtom::DOMException => "DOMException",
            PredefinedAtom::SymbolAsyncIterator => "Symbol.asyncIterator",
            PredefinedAtom::SymbolIterator => "Symbol.iterator",
            PredefinedAtom::SymbolMatch => "Symbol.match",
            PredefinedAtom::SymbolMatchAll => "Symbol.matchAll",
            PredefinedAtom::SymbolReplace => "Symbol.replace",
            PredefinedAtom::SymbolSearch => "Symbol.search",
            PredefinedAtom::SymbolSplit => "Symbol.split",
            PredefinedAtom::SymbolToPrimitive => "Symbol.toPrimitive",
            PredefinedAtom::SymbolToStringTag => "Symbol.toStringTag",
            PredefinedAtom::SymbolIsConcatSpreadable => "Symbol.isConcatSpreadable",
            PredefinedAtom::SymbolHasInstance => "Symbol.hasInstance",
            PredefinedAtom::SymbolSpecies => "Symbol.species",
            PredefinedAtom::SymbolUnscopables => "Symbol.unscopables",
        }
    }
}

#[cfg(test)]
mod test {
    use crate::{Atom, Context, IntoAtom, Runtime};

    use super::PredefinedAtom;
    #[test]
    fn string_correct() {
        static ALL_PREDEFS: &[PredefinedAtom] = &[
            PredefinedAtom::Null,
            PredefinedAtom::False,
            PredefinedAtom::True,
            PredefinedAtom::If,
            PredefinedAtom::Else,
            PredefinedAtom::Return,
            PredefinedAtom::Var,
            PredefinedAtom::This,
            PredefinedAtom::Delete,
            PredefinedAtom::Void,
            PredefinedAtom::Typeof,
            PredefinedAtom::New,
            PredefinedAtom::In,
            PredefinedAtom::Instanceof,
            PredefinedAtom::Do,
            PredefinedAtom::While,
            PredefinedAtom::For,
            PredefinedAtom::Break,
            PredefinedAtom::Continue,
            PredefinedAtom::Switch,
            PredefinedAtom::Case,
            PredefinedAtom::Default,
            PredefinedAtom::Throw,
            PredefinedAtom::Try,
            PredefinedAtom::Catch,
            PredefinedAtom::Finally,
            PredefinedAtom::FunctionKw,
            PredefinedAtom::Debugger,
            PredefinedAtom::With,
            PredefinedAtom::Class,
            PredefinedAtom::Const,
            PredefinedAtom::Enum,
            PredefinedAtom::Export,
            PredefinedAtom::Extends,
            PredefinedAtom::Import,
            PredefinedAtom::Super,
            PredefinedAtom::Implements,
            PredefinedAtom::Interface,
            PredefinedAtom::Let,
            PredefinedAtom::Package,
            PredefinedAtom::Private,
            PredefinedAtom::Protected,
            PredefinedAtom::Public,
            PredefinedAtom::Static,
            PredefinedAtom::Yield,
            PredefinedAtom::Await,
            PredefinedAtom::Empty,
            PredefinedAtom::Length,
            PredefinedAtom::Message,
            PredefinedAtom::Errors,
            PredefinedAtom::Stack,
            PredefinedAtom::Name,
            PredefinedAtom::ToString,
            PredefinedAtom::ToLocaleString,
            PredefinedAtom::ValueOf,
            PredefinedAtom::Eval,
            PredefinedAtom::Prototype,
            PredefinedAtom::Constructor,
            PredefinedAtom::Configurable,
            PredefinedAtom::Writable,
            PredefinedAtom::Enumerable,
            PredefinedAtom::Value,
            PredefinedAtom::Getter,
            PredefinedAtom::Setter,
            PredefinedAtom::Of,
            PredefinedAtom::UnderscoreProto,
            PredefinedAtom::Undefined,
            PredefinedAtom::NumberLower,
            PredefinedAtom::BooleanLower,
            PredefinedAtom::StringLower,
            PredefinedAtom::ObjectLower,
            PredefinedAtom::SymbolLower,
            PredefinedAtom::Integer,
            PredefinedAtom::Unknown,
            PredefinedAtom::ArgumentsLower,
            PredefinedAtom::Callee,
            PredefinedAtom::Caller,
            PredefinedAtom::LastIndex,
            PredefinedAtom::Target,
            PredefinedAtom::Index,
            PredefinedAtom::Input,
            PredefinedAtom::DefineProperties,
            PredefinedAtom::Apply,
            PredefinedAtom::Join,
            PredefinedAtom::Split,
            PredefinedAtom::Construct,
            PredefinedAtom::GetPrototypeOf,
            PredefinedAtom::SetPrototypeOf,
            PredefinedAtom::IsExtensible,
            PredefinedAtom::PreventExtensions,
            PredefinedAtom::Has,
            PredefinedAtom::DeleteProperty,
            PredefinedAtom::DefineProperty,
            PredefinedAtom::GetOwnPropertyDescriptor,
            PredefinedAtom::OwnKeys,
            PredefinedAtom::Add,
            PredefinedAtom::Done,
            PredefinedAtom::Next,
            PredefinedAtom::Values,
            PredefinedAtom::Source,
            PredefinedAtom::Flags,
            PredefinedAtom::Global,
            PredefinedAtom::Unicode,
            PredefinedAtom::Raw,
            PredefinedAtom::NewTarget,
            PredefinedAtom::ThisActiveFunc,
            PredefinedAtom::HomeObject,
            PredefinedAtom::ComputedField,
            PredefinedAtom::StaticComputedField,
            PredefinedAtom::ClassFieldsInit,
            PredefinedAtom::Brand,
            PredefinedAtom::HashConstructor,
            PredefinedAtom::As,
            PredefinedAtom::From,
            PredefinedAtom::Meta,
            PredefinedAtom::StarDefault,
            PredefinedAtom::Star,
            PredefinedAtom::Module,
            PredefinedAtom::Then,
            PredefinedAtom::Resolve,
            PredefinedAtom::Reject,
            PredefinedAtom::PromiseLower,
            PredefinedAtom::ProxyLower,
            PredefinedAtom::Revoke,
            PredefinedAtom::Async,
            PredefinedAtom::Exec,
            PredefinedAtom::Groups,
            PredefinedAtom::Status,
            PredefinedAtom::Reason,
            PredefinedAtom::GlobalThis,
            PredefinedAtom::Bigint,
            PredefinedAtom::ToJSON,
            PredefinedAtom::Object,
            PredefinedAtom::Array,
            PredefinedAtom::Error,
            PredefinedAtom::Number,
            PredefinedAtom::String,
            PredefinedAtom::Boolean,
            PredefinedAtom::Symbol,
            PredefinedAtom::Arguments,
            PredefinedAtom::Math,
            PredefinedAtom::JSON,
            PredefinedAtom::Date,
            PredefinedAtom::Function,
            PredefinedAtom::GeneratorFunction,
            PredefinedAtom::ForInIterator,
            PredefinedAtom::RegExp,
            PredefinedAtom::ArrayBuffer,
            PredefinedAtom::SharedArrayBuffer,
            PredefinedAtom::Uint8ClampedArray,
            PredefinedAtom::Int8Array,
            PredefinedAtom::Uint8Array,
            PredefinedAtom::Int16Array,
            PredefinedAtom::Uint16Array,
            PredefinedAtom::Int32Array,
            PredefinedAtom::Uint32Array,
            PredefinedAtom::BigInt64Array,
            PredefinedAtom::BigUint64Array,
            PredefinedAtom::Float32Array,
            PredefinedAtom::Float64Array,
            PredefinedAtom::DataView,
            PredefinedAtom::BigInt,
            PredefinedAtom::Map,
            PredefinedAtom::Set,
            PredefinedAtom::WeakMap,
            PredefinedAtom::WeakSet,
            PredefinedAtom::MapIterator,
            PredefinedAtom::SetIterator,
            PredefinedAtom::ArrayIterator,
            PredefinedAtom::StringIterator,
            PredefinedAtom::RegExpStringIterator,
            PredefinedAtom::Generator,
            PredefinedAtom::Proxy,
            PredefinedAtom::Promise,
            PredefinedAtom::PromiseResolveFunction,
            PredefinedAtom::PromiseRejectFunction,
            PredefinedAtom::AsyncFunction,
            PredefinedAtom::AsyncFunctionResolve,
            PredefinedAtom::AsyncFunctionReject,
            PredefinedAtom::AsyncGeneratorFunction,
            PredefinedAtom::AsyncGenerator,
            PredefinedAtom::EvalError,
            PredefinedAtom::RangeError,
            PredefinedAtom::ReferenceError,
            PredefinedAtom::SyntaxError,
            PredefinedAtom::TypeError,
            PredefinedAtom::URIError,
            PredefinedAtom::InternalError,
            PredefinedAtom::DOMException,
            PredefinedAtom::SymbolAsyncIterator,
            PredefinedAtom::SymbolIterator,
            PredefinedAtom::SymbolMatch,
            PredefinedAtom::SymbolMatchAll,
            PredefinedAtom::SymbolReplace,
            PredefinedAtom::SymbolSearch,
            PredefinedAtom::SymbolSplit,
            PredefinedAtom::SymbolToStringTag,
            PredefinedAtom::SymbolIsConcatSpreadable,
            PredefinedAtom::SymbolHasInstance,
            PredefinedAtom::SymbolSpecies,
            PredefinedAtom::SymbolUnscopables,
        ];

        let rt = Runtime::new().unwrap();
        let context = Context::full(&rt).unwrap();
        context.with(|ctx| {
            for predef in ALL_PREDEFS {
                let atom = predef.into_atom(&ctx).unwrap();
                assert_eq!(atom.to_string().unwrap().as_str(), predef.to_str());

                // the string of a symbol doesn't convert to the same atom.
                if predef.is_symbol() {
                    continue;
                }

                let from_str = Atom::from_str(ctx.clone(), predef.to_str()).unwrap();
                assert_eq!(
                    atom,
                    from_str,
                    "Atom `{}` from str and from redefined not equal",
                    predef.to_str()
                )
            }
        })
    }
}
