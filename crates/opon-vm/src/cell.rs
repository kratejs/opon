//! The header every heap cell starts with, and the kinds of cell.

/// What a cell is. The order matters: see [`Kind::is_object`] and
/// [`Kind::is_callable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Kind {
    /// Memory on a free list.
    Free = 0,
    String,
    Symbol,
    BigInt,
    // Internal cells, never seen as a JavaScript value.
    Shape,
    Accessor,
    /// Values owned by exactly one object: out-of-line property slots.
    Slots,
    Elements,
    SparseElements,
    /// Captured variables.
    Scope,
    /// Any other internal cell with Rust data. See `native::Internal`.
    Internal,

    // Objects from here on.
    /// No internal slots: `{}`, prototypes, errors' prototypes, ...
    Object,
    Array,
    /// The arguments object, unmapped or mapped.
    Arguments,
    Error,
    Boolean,
    Number,
    StringObject,
    SymbolObject,
    BigIntObject,
    Date,
    RegExp,
    Map,
    Set,
    WeakMap,
    WeakSet,
    WeakRef,
    FinalizationRegistry,
    ArrayBuffer,
    SharedArrayBuffer,
    TypedArray,
    DataView,
    Promise,
    Generator,
    AsyncGenerator,
    /// Any built-in iterator, told apart by its data's type.
    Iterator,
    ModuleNamespace,
    Global,
    /// `Object(callable: false)` proxies. Callable ones are `CallableProxy`.
    Proxy,
    /// Built-ins with Rust data and no kind of their own (Temporal, Intl, ...)
    /// and host classes. Told apart by the data's type.
    Native,

    // Callable objects from here on.
    Function,
    NativeFunction,
    BoundFunction,
    CallableProxy,
}

impl Kind {
    #[inline(always)]
    pub const fn is_object(self) -> bool {
        self as u8 >= Kind::Object as u8
    }
    #[inline(always)]
    pub const fn is_callable(self) -> bool {
        self as u8 >= Kind::Function as u8
    }
}

/// The first 8 bytes of every cell. Compiled code relies on this layout.
/// Aligned like the values that follow it.
#[derive(Clone, Copy, Debug)]
#[repr(C, align(8))]
pub struct Cell {
    /// Objects: the shape id. Strings: `SHAPE_STRING`. Scopes: the slot count.
    pub shape: u32,
    pub kind: Kind,
    /// Collector state. Owned by `heap`.
    pub gc: u8,
    /// Meaning depends on the kind.
    pub flags: u16,
}

/// Object flags, in `Cell::flags`.
pub mod flag {
    /// Named or indexed property access has kind-specific behaviour, so
    /// generic fast paths do not apply.
    pub const EXOTIC: u16 = 1 << 0;
    /// Some shape has this object as its prototype.
    pub const IS_PROTOTYPE: u16 = 1 << 1;
    /// `[[Extensible]]` is false.
    pub const NON_EXTENSIBLE: u16 = 1 << 2;
    /// Dense elements may not be written in place (frozen, or shared copy).
    pub const ELEMENTS_READONLY: u16 = 1 << 3;
    /// Arrays: `length` is not writable.
    pub const LENGTH_READONLY: u16 = 1 << 4;
    /// Functions: `length`, `name` and `prototype` do not exist yet.
    pub const LAZY_FUNCTION: u16 = 1 << 5;
    /// The object, or something on its prototype chain when it was last
    /// checked, may hold integer-keyed properties while being a prototype.
    pub const HAS_INDEXED: u16 = 1 << 6;
    /// `[[IsHTMLDDA]]`
    pub const IS_HTMLDDA: u16 = 1 << 7;
    /// A bytecode or native function that has `[[Construct]]`.
    pub const CONSTRUCTOR: u16 = 1 << 8;
    /// A class constructor: throws when called without `new`.
    pub const CLASS: u16 = 1 << 9;
    /// An error that stands for an exception code must not catch.
    pub const UNCATCHABLE: u16 = 1 << 15;
    /// Some properties are made when they are first looked at. See `lazy`.
    pub const LAZY_PROPERTIES: u16 = 1 << 10;
}
