//! The instruction set.
//!
//! An instruction is one 64-bit word:
//!
//! ```text
//!   0      8      16         32         48         64
//!   |  op  |  x   |    a     |    b     |    c     |
//!                            |        imm32        |
//! ```
//!
//! `a`, `b` and `c` are registers unless stated otherwise. `ic` is an index
//! into the function's inline caches, held in `c` and, for its high bits, `x`.
//! `k` is an index into the constants. Jump offsets count instructions from
//! the one after the jump. Where `x` is unused by an arithmetic instruction,
//! the interpreter records there which operand types it has seen.
//!
//! Registers `0..param_count` hold the parameters. The two registers below the
//! window hold the callee and `this`.

macro_rules! ops {
    ($($(#[doc = $doc:expr])* $name:ident,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum Op { $($(#[doc = $doc])* $name),* }
        pub const OP_COUNT: usize = [$(Op::$name),*].len();
        const OP_NAMES: [&str; OP_COUNT] = [$(stringify!($name)),*];
    };
}

ops! {
    // --- Moves and constants ---
    /// `a = b`
    Mov,
    /// `a = imm32` as an integer
    LoadInt,
    /// `a = k[imm32]`
    LoadConst,
    /// `a..=a + x =` the value whose encoding is `imm32`: undefined, null, a
    /// boolean or empty
    LoadSpecial,
    /// `a = this`
    LoadThis,
    /// Replaces a sloppy function's `this` by the object it stands for.
    CoerceThis,
    /// `a =` the running function
    LoadCallee,
    /// `a =` the scope the running function was created in
    LoadScope,
    /// `a =` the running function's home object
    LoadHome,
    /// `a =` the prototype of `b`: what `super()` calls, or where `super.x`
    /// is looked up
    LoadSuperConstructor,
    /// `a = new.target`
    LoadNewTarget,
    /// `a =` the arguments object. `x` is 0 for an unmapped one, 1 for a mapped
    /// one, whose variables live in the scope `b`, and 2 for a mapped one of a
    /// function without parameters
    LoadArguments,
    /// `a =` an array of the arguments from number `b` on
    LoadRest,

    // --- Arithmetic. `x` is type feedback. ---
    Add, Sub, Mul, Div, Mod, Exp,
    BitAnd, BitOr, BitXor, Shl, Shr, UShr,
    /// `a = b + c`, where `c` is a signed 16-bit integer. Likewise below.
    AddI,
    SubI,
    MulI,
    BitAndI,
    BitOrI,
    ShlI,
    ShrI,
    UShrI,
    /// `a = -b`
    Neg,
    BitNot,
    /// `a = b + 1` for a `b` that is already numeric
    Inc,
    Dec,
    /// `a = ToNumber(b)`
    ToNumber,
    ToNumeric,

    // --- Tests ---
    /// `a = !b`
    Not,
    Typeof,
    Eq, Ne, StrictEq, StrictNe, Lt, Le, Gt, Ge,
    In,
    InstanceOf,

    // --- Jumps ---
    /// Jumps by `imm32`.
    Jmp,
    /// Jumps by `imm32` when `a` is truthy.
    JTrue,
    JFalse,
    JNullish,
    JNotNullish,
    JUndefined,
    JNotUndefined,
    /// Jumps by the signed 16-bit `c` when `a < b`. `x` is type feedback.
    JLt, JLe, JGt, JGe,
    /// When not `a < b`, which NaN makes different from `a >= b`.
    JNotLt, JNotLe, JNotGt, JNotGe,
    JEq, JNe, JStrictEq, JStrictNe,
    /// As above; `b` is a signed 16-bit integer.
    JLtI, JLeI, JGtI, JGeI,
    JNotLtI, JNotLeI, JNotGtI, JNotGeI,
    JStrictEqI, JStrictNeI,
    /// `k[imm32]` is a jump table for the integer in `a`; falls through when
    /// it is not in the table.
    Switch,

    // --- Conversions ---
    ToString,
    /// `a = ToPropertyKey(b)`. If `c` is another register than `b`, it holds
    /// the object to be accessed: null and undefined are reported first.
    ToKey,
    ToObject,
    /// `a =` the strings and values `b..b + c` joined, each by `ToString`
    Concat,

    // --- Variables ---
    /// `a =` a new scope with `c` slots and parent `b`. `x` is 1 when slots
    /// start uninitialised instead of undefined. An extra word follows: the
    /// index of the scope's names in `scope_names`, or `u32::MAX`.
    NewScope,
    /// `a =` a copy of scope `b`: a loop's next iteration
    CopyScope,
    /// `a =` slot `c` of the scope `x` levels above scope `b`
    GetScoped,
    /// The same, throwing a ReferenceError when the slot is empty. The extra
    /// word is the constant that names the variable.
    GetScopedCheck,
    /// slot `c` of the scope `x` levels above scope `b` `= a`
    PutScoped,
    /// `a =` the scope `c` levels above `b`
    ScopeUp,
    /// Throws a ReferenceError naming `k[imm32]` when `a` is empty.
    CheckInit,
    /// Throws a ReferenceError unless `a` (a derived constructor's `this`) is set.
    CheckThis,
    /// Throws a ReferenceError when `a` is not empty: `super()` ran twice.
    CheckThisUnset,
    /// `a =` the variable that slot `c` of the scope `x` above `b` imports.
    /// The extra word is the constant that names it.
    GetImport,
    /// `a =` global variable `ic`
    GetGlobal,
    /// The same, but undefined when there is no such variable.
    GetGlobalOrUndefined,
    /// Global variable `ic` `= a`
    PutGlobal,
    /// Initialises the global lexical variable `ic` with `a`.
    InitGlobal,
    /// `a =` variable `k[c + x << 16]`, looked up by name from scope `b`:
    /// used under `with` and sloppy direct `eval`
    GetDynamic,
    GetDynamicOrUndefined,
    /// `a, a + 1 =` the variable and the `this` for calling it
    GetDynamicCallee,
    /// `a =` a reference to a variable by name: the object or scope that has
    /// it now, or undefined
    ResolveDynamic,
    /// Variable `k[...]` of the reference in `b` `= a`
    PutResolved,
    /// `a =` variable `k[...]` of the reference in `b`
    GetResolved,
    DeleteDynamic,
    /// `a =` a scope over the object `b`, for `with`; `c` is the parent
    WithScope,

    // --- Properties ---
    /// `a = b[ic.key]`
    GetProp,
    /// `a[ic.key] = b`
    PutProp,
    /// `a = b[ic.key]; a + 1 = b`: the callee and `this` of a method call
    GetMethod,
    /// `a = b[c]`. `x` is feedback.
    GetIndex,
    /// `a[b] = c`
    PutIndex,
    /// `a = b[c]; a + 1 = b`
    GetIndexMethod,
    /// Defines `ic.key` on `a` with value `b`: literals and class fields
    DefineProp,
    /// `a[b] = c`, defining
    DefineIndex,
    /// Defines method `c` on `a` under key `b`. `x`: see `method_flag`.
    DefineMethod,
    /// `a = delete b[c]`
    Delete,
    /// `a = super[c]`; `b` and `b + 1` hold `this` and the home object's
    /// prototype
    GetSuper,
    /// `super[c] = a`; `b` as above
    PutSuper,
    /// `a = b.#c`, where `c` holds the private symbol. The extra word of this and
    /// the next two has the index of an inline cache, whose key counts for
    /// nothing: a class that is evaluated twice has other symbols each time.
    GetPrivate,
    /// `a.#b = c`
    PutPrivate,
    /// Adds private element `b` with value `c` to `a`. `x`: see `method_flag`.
    DefinePrivate,
    /// `a = #b in c`
    HasPrivate,
    /// Sets the prototype of the literal `a` to `b` if that is an object or null.
    SetProto,

    // --- Creation ---
    /// `a = {}` with room for `b` properties
    NewObject,
    /// `a =` an object with the keys of `literals[c + x << 16]` and values
    /// from register `b` on
    NewObjectLiteral,
    /// `a =` an array of registers `b..b + c`
    NewArray,
    /// `a =` a copy of the constant array `k[imm32]`
    CopyArray,
    /// Appends `b` to the array `a`. `b == a` appends a hole.
    ArrayPush,
    /// Appends everything `b` iterates over to the array `a`.
    ArraySpread,
    /// `a =` a closure of `functions[c + x << 16]` over scope `b`
    NewClosure,
    /// Sets the object `super` starts from: `a` is the function, `b` the home.
    SetHome,
    /// Names the anonymous function `a` after key `b`. `x`: 1 `get`, 2 `set`.
    SetName,
    /// `a` = class constructor `functions[c + x << 16]`, `a + 1` = its
    /// prototype object. `b` holds the superclass, or empty without `extends`;
    /// `a + 2` holds the scope.
    NewClass,

    // --- Calls. The window at `b` is: callee, this, arguments. An extra
    // word follows each: the interpreter keeps the last callee there. ---
    /// `a =` call the window at `b` with `c` arguments
    Call,
    /// Replaces the running frame.
    TailCall,
    /// `a = new`; the window's second register holds `new.target`
    New,
    /// `a =` direct eval of the window at `b` if the callee is `eval`, else a
    /// call. The extra word is an index into `eval_sites`. With `x` set, a
    /// callee other than `eval` is left to the `TailCall` after the next
    /// instruction.
    CallEval,
    // --- The same without the extra word; the only argument is an array. ---
    CallSpread,
    NewSpread,
    /// `a = super(...)`: window as `New`, `x` is 1 when spread
    SuperCall,

    // --- Leaving ---
    Ret,
    RetUndefined,
    Throw,
    /// Throws an error of type `a` (see `ErrorType`) with message `k[imm32]`.
    ThrowError,
    /// `a =` the caught exception; the first instruction of a handler
    Catch,

    // --- Iteration. An iterator takes three registers: the object, its
    // `next` method and its state, which only these instructions read. ---
    /// `a..a + 3 =` iterator of `b`; `x` is 1 for an async one, 2 for one
    /// whose `next` can be called: no short cut for arrays
    GetIterator,
    /// `a =` next value of the iterator at `b`, or jumps by `c` when done.
    /// If this throws, the iterator counts as done.
    IterNext,
    /// Closes the iterator at `a` unless it is done. `x` is 1 when an
    /// exception is being handled, whose place no new one may take.
    IterClose,
    /// `a =` what calling `next` of the iterator at `b` returns, unchecked
    IterCall,
    /// `a =` value of the iterator result `b`, or jumps by `c` when done
    IterUnwrap,
    /// `a =` what the `return` method of the iterator at `b` returns, or jumps
    /// by `c` when there is no such method
    IterReturn,
    /// Marks the iterator at `a` as done.
    IterDone,
    /// `a..a + 2 =` enumerator over the keys of `b`
    ForInStart,
    /// `a =` next key of the enumerator at `b`, or jumps by `c`
    ForInNext,

    // --- Generators and async functions ---
    /// Creates the generator object, suspends the body and returns it.
    InitialYield,
    /// Suspends with value `b`. On resumption `a` is the value sent and
    /// `a + 1` the mode (see `resume`). Bits of `x`: 1 leaves a throw to the
    /// code instead of throwing, 2 says `b` is an iterator result already.
    Yield,
    /// `a = await b`
    Await,
    /// Resumes the inner iterator `b` of a `yield*`: calls its method for the
    /// mode in `c + 1` with the value in `c`. `a =` the result, or empty when
    /// there is no such method.
    IterResume,

    // --- The rest ---
    /// `a = runtime function x(b..b + c)`: see `RuntimeFn`
    Runtime,
    Debugger,
    /// A word that belongs to the instruction before it.
    Extra,
}

impl Op {
    #[inline(always)]
    pub fn from_u8(n: u8) -> Op {
        debug_assert!((n as usize) < OP_COUNT);
        // SAFETY: instructions are only made from an `Op`, or checked when
        // they are read from serialized form.
        unsafe { std::mem::transmute(n) }
    }
    pub fn name(self) -> &'static str {
        OP_NAMES[self as usize]
    }
    /// Whether an `Extra` word follows.
    pub fn has_extra(self) -> bool {
        use Op::*;
        matches!(
            self,
            NewScope
                | GetScopedCheck
                | GetImport
                | Call
                | TailCall
                | New
                | CallEval
                | GetPrivate
                | PutPrivate
                | DefinePrivate
        )
    }
    /// Whether the jump offset is the 16-bit `c`.
    pub fn jumps_by_c(self) -> bool {
        (Op::JLt as u8..=Op::JStrictNeI as u8).contains(&(self as u8))
            || matches!(
                self,
                Op::IterNext | Op::IterUnwrap | Op::IterReturn | Op::ForInNext
            )
    }
    pub fn jumps_by_imm(self) -> bool {
        (Op::Jmp as u8..=Op::JNotUndefined as u8).contains(&(self as u8))
    }
}

/// Type feedback, in `x` of arithmetic and comparisons.
pub mod seen {
    pub const INT: u8 = 1;
    pub const DOUBLE: u8 = 2;
    pub const STRING: u8 = 4;
    /// Anything else, including mixed operands of `+`.
    pub const OTHER: u8 = 8;
    /// Integer operands gave a result that is no int32.
    pub const OVERFLOW: u8 = 16;
    /// Both operands were objects.
    pub const OBJECT: u8 = 32;
}

/// Feedback in `x` of `GetIndex` and `PutIndex`. The high half is 0, or one
/// more than the element type of the typed array seen, or 15 for several.
pub mod seen_index {
    /// An element that a plain array has.
    pub const ARRAY: u8 = 1;
    /// A hole or an index past the end; for writes, also appending.
    pub const HOLE: u8 = 2;
    /// A character of a string.
    pub const STRING: u8 = 4;
    pub const OTHER: u8 = 8;
    pub const TYPED_SHIFT: u8 = 4;
    pub const TYPED_MANY: u8 = 15;
    /// Instead of an element type: a string or symbol as the key to a property
    /// of an object.
    pub const NAMED: u8 = 14;
    /// Likewise: an element of an object that is not exotic, such as an arguments
    /// object that shares nothing with parameters, or a plain object.
    pub const ARGUMENTS: u8 = 13;
}

pub mod method_flag {
    pub const METHOD: u8 = 0;
    pub const GETTER: u8 = 1;
    pub const SETTER: u8 = 2;
    /// A field, for `DefinePrivate`.
    pub const FIELD: u8 = 3;
    pub const KIND: u8 = 3;
    pub const ENUMERABLE: u8 = 4;
    /// The function takes its name from the key.
    pub const SET_NAME: u8 = 8;
}

/// What `AddDecorated` is told about an element: its kind, whether it is static,
/// and its number.
pub mod decorated {
    pub const METHOD: i32 = 0;
    pub const GETTER: i32 = 1;
    pub const SETTER: i32 = 2;
    pub const FIELD: i32 = 3;
    pub const ACCESSOR: i32 = 4;
    pub const CLASS: i32 = 5;
    pub const KIND: i32 = 7;
    pub const STATIC: i32 = 8;
    pub const INDEX_SHIFT: u32 = 4;

    /// Whose `addInitializer` functions.
    pub const OF_INSTANCES: i32 = 0;
    pub const OF_STATICS: i32 = 1;
    pub const OF_CLASS: i32 = 2;
}

/// How a suspended function was resumed.
pub mod resume {
    pub const NEXT: i32 = 0;
    pub const RETURN: i32 = 1;
    pub const THROW: i32 = 2;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ErrorType {
    Error,
    Type,
    Range,
    Syntax,
    Reference,
}

/// Operations too rare to have an instruction. Arguments are consecutive
/// registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RuntimeFn {
    /// (k: template index) → the template object
    TemplateObject,
    /// (k: pattern, k: flags) → RegExp
    NewRegExp,
    /// (specifier, options, phase) → promise
    ImportCall,
    /// () → import.meta
    ImportMeta,
    /// (target, source, excluded keys...) copies own enumerable properties
    CopyDataProperties,
    /// (k: description) → a new private name
    NewPrivateName,
    /// (constructor, function or undefined) sets what initialises fields
    SetFieldInitializer,
    /// (constructor, this) adds the constructor's private methods to a new
    /// object → the function that initialises its fields, or undefined
    FieldInitializer,
    /// (constructor, key, function, `method_flag` kind) records a private
    /// method for `FieldInitializer`
    AddPrivateMethod,
    /// (target, key, storage name) defines the accessor of an `accessor` field;
    /// `key` may be private, then as `AddPrivateMethod` if (is static) is false
    DefineAutoAccessor,
    /// Checks a computed static class key against "prototype".
    CheckStaticKey,
    /// () → a new list of resources to dispose of
    NewDisposables,
    /// (list, value, is_async) adds a `using` resource
    AddDisposable,
    /// (list, completion kind, completion value) disposes of the next
    /// resource. An error it throws is folded into the completion, in place.
    /// Returns a value to await, or empty when the list is done.
    DisposeNext,
    /// (error, completion kind, completion value) folds in an error that came
    /// from awaiting.
    DisposeFailed,
    /// () → the realm's `this`
    GlobalThis,
    /// () → the record of a class with decorators, which `opon-vm`'s
    /// `decorators` explains, and so the next five
    NewDecorations,
    /// (record, decorator, its `this`)
    AddDecorator,
    /// (record, target, key, value, what: see `decorated`) defines an element
    /// with the decorators added since the last one
    AddDecorated,
    /// (record, class, name) → the class to use from now on
    ApplyDecorators,
    /// (record, `this`, value, number) → the initial value of a field
    InitDecorated,
    /// (record, `this`, number of a field, or `-1 - decorated::OF_...`) runs
    /// what `addInitializer` was given
    FinishDecorated,
    /// Declares a script's or sloppy eval's variables. Arguments are unused:
    /// the names are in the function's `declarations`.
    DeclareGlobals,
    DeclareEvalVars,
    /// (name, value) assigns a variable that this eval code declared
    AssignEvalVar,
    /// (value) → value, throwing a TypeError unless it is an object
    RequireObject,
    /// (value) throws a TypeError for null and undefined
    RequireObjectCoercible,
    /// (generator) for `AsyncGenerator` completion
    AsyncGeneratorReturn,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Instr(pub u64);

impl Instr {
    #[inline(always)]
    pub const fn abc(op: Op, x: u8, a: u16, b: u16, c: u16) -> Instr {
        Instr(op as u64 | (x as u64) << 8 | (a as u64) << 16 | (b as u64) << 32 | (c as u64) << 48)
    }
    #[inline(always)]
    pub const fn a_imm(op: Op, x: u8, a: u16, imm: i32) -> Instr {
        Instr(op as u64 | (x as u64) << 8 | (a as u64) << 16 | (imm as u32 as u64) << 32)
    }
    /// `c` and `x` hold a 24-bit index.
    #[inline(always)]
    pub const fn ab_index(op: Op, a: u16, b: u16, index: u32) -> Instr {
        Instr::abc(op, (index >> 16) as u8, a, b, index as u16)
    }
    #[inline(always)]
    pub const fn extra(word: u32) -> Instr {
        Instr(Op::Extra as u64 | (word as u64) << 32)
    }
    #[inline(always)]
    pub fn op(self) -> Op {
        Op::from_u8(self.0 as u8)
    }
    #[inline(always)]
    pub const fn x(self) -> u8 {
        (self.0 >> 8) as u8
    }
    #[inline(always)]
    pub const fn a(self) -> usize {
        (self.0 >> 16) as u16 as usize
    }
    #[inline(always)]
    pub const fn b(self) -> usize {
        (self.0 >> 32) as u16 as usize
    }
    #[inline(always)]
    pub const fn c(self) -> usize {
        (self.0 >> 48) as usize
    }
    #[inline(always)]
    pub const fn b_signed(self) -> i32 {
        (self.0 >> 32) as i16 as i32
    }
    #[inline(always)]
    pub const fn c_signed(self) -> i32 {
        (self.0 >> 48) as i16 as i32
    }
    #[inline(always)]
    pub const fn imm(self) -> i32 {
        (self.0 >> 32) as i32
    }
    #[inline(always)]
    pub const fn index(self) -> usize {
        self.c() | (self.x() as usize) << 16
    }
}

impl std::fmt::Debug for Instr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (op, x) = (self.op(), self.x());
        if op.jumps_by_imm() || matches!(op, Op::LoadInt | Op::LoadConst | Op::LoadSpecial) {
            write!(f, "{:<16} r{} {}", op.name(), self.a(), self.imm())
        } else {
            write!(
                f,
                "{:<16} r{} r{} {} x{x}",
                op.name(),
                self.a(),
                self.b(),
                self.c_signed()
            )
        }
    }
}
