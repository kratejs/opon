//! The optimizer's intermediate representation: SSA values in basic blocks.
//!
//! A value is a machine word; its [`Repr`] says how the bits stand for a
//! JavaScript value, its [`Ty`] what that value can be. The frame's registers
//! in memory are written only by [`Op::StoreReg`], which the builder places
//! where something may look at them, and by exits. Adapted from Velo's
//! optimizing tier.

use opon_syntax::names::FxHashMap;
pub use opon_vm::machine::Address;

/// Keys here are small numbers, which need no strong hash.
pub type HashMap<K, V> = FxHashMap<K, V>;

/// The operands of an instruction.
pub type Args = Small<V, 6>;

/// A list that mostly has few elements, which then are in place.
#[derive(Clone)]
pub enum Small<T, const N: usize> {
    Few(u8, [T; N]),
    Many(Vec<T>),
}
impl Args {
    pub const NONE: Args = Args::Few(0, [0; 6]);
}
impl<T: Copy + Default, const N: usize> Small<T, N> {
    #[inline]
    pub fn push(&mut self, new: T) {
        match self {
            Small::Few(n, all) if (*n as usize) < N => {
                all[*n as usize] = new;
                *n += 1;
            }
            Small::Few(_, all) => {
                let mut many = Vec::with_capacity(N * 2);
                many.extend_from_slice(all);
                many.push(new);
                *self = Small::Many(many);
            }
            Small::Many(many) => many.push(new),
        }
    }
    pub fn truncate(&mut self, len: usize) {
        match self {
            Small::Few(n, _) => *n = (*n).min(len as u8),
            Small::Many(many) => many.truncate(len),
        }
    }
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        *self = self.iter().copied().filter(|v| keep(v)).collect();
    }
}
impl<T: Copy + Default, const N: usize> Default for Small<T, N> {
    #[inline]
    fn default() -> Small<T, N> {
        Small::Few(0, [T::default(); N])
    }
}
impl<T, const N: usize> std::ops::Deref for Small<T, N> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        match self {
            Small::Few(n, all) => &all[..*n as usize],
            Small::Many(many) => many,
        }
    }
}
impl<T, const N: usize> std::ops::DerefMut for Small<T, N> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        match self {
            Small::Few(n, all) => &mut all[..*n as usize],
            Small::Many(many) => many,
        }
    }
}
impl<T: Copy + Default, const N: usize> From<&[T]> for Small<T, N> {
    #[inline]
    fn from(from: &[T]) -> Small<T, N> {
        if from.len() > N {
            return Small::Many(from.to_vec());
        }
        let mut all = [T::default(); N];
        all[..from.len()].copy_from_slice(from);
        Small::Few(from.len() as u8, all)
    }
}
impl<T: Copy + Default, const N: usize> From<Vec<T>> for Small<T, N> {
    fn from(from: Vec<T>) -> Small<T, N> {
        if from.len() > N {
            Small::Many(from)
        } else {
            from.as_slice().into()
        }
    }
}
impl<T: Copy + Default, const N: usize, const M: usize> From<[T; M]> for Small<T, N> {
    #[inline]
    fn from(from: [T; M]) -> Small<T, N> {
        from.as_slice().into()
    }
}
impl<T: Copy + Default, const N: usize> FromIterator<T> for Small<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Small<T, N> {
        let mut all = Small::default();
        iter.into_iter().for_each(|v| all.push(v));
        all
    }
}
impl<T: PartialEq, const N: usize> PartialEq for Small<T, N> {
    fn eq(&self, other: &Small<T, N>) -> bool {
        **self == **other
    }
}
impl<T: Eq, const N: usize> Eq for Small<T, N> {}
impl<T: std::hash::Hash, const N: usize> std::hash::Hash for Small<T, N> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}
impl<T: std::fmt::Debug, const N: usize> std::fmt::Debug for Small<T, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

/// Something about each value, by number; mostly there is nothing to say.
pub struct PerValue<T>(Vec<Option<T>>);
impl<T> Default for PerValue<T> {
    fn default() -> PerValue<T> {
        PerValue(Vec::new())
    }
}
impl<T> PerValue<T> {
    #[inline]
    pub fn get(&self, v: V) -> Option<&T> {
        self.0.get(v as usize)?.as_ref()
    }
    pub fn insert(&mut self, v: V, what: T) {
        let i = v as usize;
        if i >= self.0.len() {
            self.0.resize_with((i + 1).max(self.0.len() * 2), || None);
        }
        self.0[i] = Some(what);
    }
    /// Forgets the values from `v` on.
    pub fn truncate(&mut self, v: V) {
        self.0.truncate(v as usize);
    }
}

/// A value.
pub type V = u32;
/// A basic block.
pub type B = u32;
/// What an exit must make true of the interpreter's state.
pub type S = u32;

pub const NO_VALUE: V = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Repr {
    /// A `Value`, as memory holds it.
    Word,
    /// An int32 in the low half. The upper half is zero.
    I32,
    /// 0 or 1.
    Bool,
    /// A double, in a float register. Any NaN.
    F64,
    /// An address, length or count; not a JavaScript value.
    Raw,
}

/// A set of types a value may have.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ty(pub u16);

#[allow(dead_code)]
impl Ty {
    /// An int32 that is encoded as one.
    pub const INT: Ty = Ty(1);
    /// A number that is encoded as a double.
    pub const DOUBLE: Ty = Ty(2);
    pub const NUMBER: Ty = Ty(3);
    pub const BOOL: Ty = Ty(4);
    pub const UNDEFINED: Ty = Ty(8);
    pub const NULL: Ty = Ty(16);
    pub const NULLISH: Ty = Ty(24);
    pub const STRING: Ty = Ty(32);
    pub const ARRAY: Ty = Ty(64);
    pub const FUNCTION: Ty = Ty(128);
    /// Any other object.
    pub const OTHER_OBJECT: Ty = Ty(256);
    pub const OBJECT: Ty = Ty(64 | 128 | 256);
    /// Symbols and BigInts.
    pub const OTHER_CELL: Ty = Ty(512);
    /// A hole, an uninitialised binding, or an internal cell such as a scope.
    pub const INTERNAL: Ty = Ty(1024);
    pub const CELL: Ty = Ty(Ty::OBJECT.0 | Ty::STRING.0 | Ty::OTHER_CELL.0);
    /// Anything JavaScript can see.
    pub const ANY: Ty = Ty(1023);
    pub const ALL: Ty = Ty(2047);
    pub const NONE: Ty = Ty(0);

    pub fn is(self, of: Ty) -> bool {
        self.0 & !of.0 == 0
    }
    pub fn may(self, be: Ty) -> bool {
        self.0 & be.0 != 0
    }
    pub fn or(self, other: Ty) -> Ty {
        Ty(self.0 | other.0)
    }
    pub fn and(self, other: Ty) -> Ty {
        Ty(self.0 & other.0)
    }
}
impl std::fmt::Debug for Ty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if *self == Ty::ANY {
            return f.write_str("any");
        }
        if *self == Ty::ALL {
            return f.write_str("all");
        }
        const NAMES: [&str; 11] = [
            "int", "dbl", "bool", "undef", "null", "str", "arr", "fn", "obj", "sym", "internal",
        ];
        let names: Vec<&str> = (0..11)
            .filter(|i| self.0 >> i & 1 != 0)
            .map(|i| NAMES[i])
            .collect();
        f.write_str(&names.join("|"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntOp {
    Add,
    Sub,
    Mul,
    And,
    Or,
    Xor,
    Shl,
    /// Arithmetic shift right.
    Sar,
    /// Logical shift right.
    Shr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatOp {
    Add,
    Sub,
    Mul,
    Div,
}

/// Operations on one double.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatFn {
    Neg,
    Abs,
    Sqrt,
    Floor,
    Ceil,
    Trunc,
}

/// Conditions on integers. The `U` ones are unsigned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cc {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Ult,
    Uge,
}
/// Conditions on doubles, all false for NaN.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatCc {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}
/// What a memory access moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Width {
    /// 8 bytes: a `Value` or an address.
    B8,
    /// 4 bytes, zero-extended.
    B4,
    U8,
    I8,
    U16,
    I16,
    /// A double.
    F64,
    /// A float, widened to a double when read.
    F32,
}

/// A Rust function that is called with values and gives one back. It neither
/// runs JavaScript nor throws nor looks at frames; it may collect garbage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Leaf {
    pub address: Address,
    pub name: &'static str,
    /// Its result depends on its arguments only.
    pub pure: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Op {
    /// A constant of the value's representation.
    Const(u64),
    /// One argument per predecessor.
    Phi,
    /// The frame register, as a word.
    LoadReg(i32),
    /// Frame register `= args[0]`, boxed.
    StoreReg(i32),

    // --- Conversions that cannot fail ---
    /// Any representation to a word.
    Box,
    /// A word known to be an int.
    UnboxInt,
    /// A word known to be a number, or an int, to a double.
    ToF64,
    /// A word known to be a boolean.
    UnboxBool,
    /// `ToInt32` of a double.
    TruncF64,
    /// The int as an unsigned number.
    U32ToF64,
    /// 0 or 1.
    BoolToInt,
    /// The low half of an address or length.
    Low32,
    /// The int cut to 0..=255.
    ClampU8,
    /// The number that these bytes, loaded as an integer, are from the last to
    /// the first: an int, or a double for `F64` and `F32`.
    FromSwapped(Width),
    /// The other way round: the integer to store for a number.
    ToSwapped(Width),
    /// The same bits, of which more is known where this is.
    Refine,

    // --- Checks. They leave at the state when they fail. ---
    /// A word or a double that is an int32. -0 fails unless the flag is set.
    CheckInt {
        zero_sign: bool,
    },
    /// A word that is a number, to a double.
    CheckNumber,
    /// The word has one of these types.
    CheckTy(Ty),
    /// The object, known to be a cell, has this shape.
    CheckShape(u32),
    /// The word is this one.
    CheckWord(u64),
    /// The word is a function with the code at this address.
    CheckCode(u64),
    /// The boolean has this value.
    Guard(bool),
    /// `args[0]` is below `args[1]`, unsigned.
    CheckIndex,
    /// The 32 bits of the runtime at this offset have this value.
    CheckRuntime32(u32, u32),
    /// The 8 bits likewise.
    CheckRuntime8(u32, u8),
    /// The object's kind and flags, masked by the first, equal the second.
    CheckHeader(u32, u32),
    /// Leaves always.
    Exit,

    // --- Arithmetic ---
    Int(IntOp),
    /// Leaves on overflow and, for `Mul`, when the result is -0.
    IntChecked(IntOp),
    /// A non-negative by a positive int, by a constant or checked before.
    IntMod,
    /// The exact quotient; leaves when there is none.
    IntDivExact,
    Float(FloatOp),
    FloatFn(FloatFn),
    IntMin,
    IntMax,
    FloatMin,
    FloatMax,

    // --- Tests, giving booleans ---
    /// Of the low 32 bits.
    Cmp(Cc),
    /// Of all 64 bits.
    CmpWord(Cc),
    CmpFloat(FloatCc),
    /// Whether the object, known to be a cell, has this shape.
    HasShape(u32),
    /// Whether the word has one of these types.
    IsTy(Ty),
    Truthy,
    /// `===` of two words.
    StrictEq,
    /// The first word if it is an object, else the second.
    ObjectOr,
    Not,

    // --- Memory ---
    /// `[args[0] + disp]`
    Load(Width, i32),
    /// `[args[0] + args[1] * scale + disp]`
    LoadIndexed(Width, u8, i32),
    /// Of the elements `args[0]` with length `args[2]` the one at `args[1]`,
    /// or undefined if there is none.
    ElementOrUndefined,
    /// `[args[0] + disp] = args[1]`
    Store(Width, i32),
    /// `[args[0] + args[1] * scale + disp] = args[2]`
    StoreIndexed(Width, u8, i32),
    /// `dword [args[0] + disp] = imm`
    StoreImm32(i32, u32),

    // --- Allocation ---
    /// An address inside the cell `args[0]`.
    AddRaw(i32),
    /// A new cell of the size with this header, contents undefined past it.
    Alloc {
        size: u32,
        header: u64,
    },

    // --- Calls ---
    CallLeaf(Leaf),
    /// A leaf that takes the runtime, but whose result, a primitive, depends on
    /// the operands only, and which changes nothing that code can see.
    PureLeaf(Leaf),
    /// The property of `args[0]` with the key at this address, from the table
    /// that all code shares, or empty if that does not tell. With 0, the key is
    /// the value `args[1]`.
    GetShared(u64),
    /// Assigns `args[1]` to such a property of `args[0]`, with `args[2]` as key
    /// if that is needed. Says whether it could.
    PutShared(u64),
    /// The code unit of the string `args[0]` at `args[1]`, which is inside it.
    CharCode,
    /// Steps the iterator `args[0]` of a map, or else of a set, as the functions
    /// of `native::stepper` do and with their answers: of entries if `pairs`.
    StepTable {
        of_map: bool,
        pairs: bool,
    },
    /// Two strings joined, or empty if that would be too long.
    Concat,
    /// The string of the one code unit `args[0]`.
    CharString,
    /// Calls a helper of `opon_vm::native` for the instruction at a pc. The
    /// frame's registers are in memory.
    CallHelper(Address, &'static str),
    /// Likewise a helper that answers with a boolean.
    CallTest(Address, &'static str),
    /// Calls the function whose window is at the register: see `CallSite`.
    CallJs(u32),
    /// Leaves if the frame is one a tail call cannot take over, or if there is
    /// no room for this many registers.
    CheckTail(u32),
    /// Lets a function, whose window is where the frame's own was, take over
    /// the frame: see `CallSite`. Never comes back.
    TailCallJs(u32),
    /// The same for any callee, in the frame's registers as the instruction
    /// says. Gives the result if the callee needed no frame.
    TailCallAny,
    /// Pushes the inlined frames of the context, up to and including it.
    PushFrames(u32),
    /// Pops them.
    PopFrames(u32),
    /// Counts `args[0]` down by one and does what is due when it gets to zero.
    Fuel,
    /// Returns a word from the outermost frame. Leaves at the state when the
    /// frame is of a special sort.
    Return,
}

impl Op {
    /// Must stay even if the result is not used.
    pub fn has_effect(&self) -> bool {
        match self {
            Op::StoreReg(_)
            | Op::CheckInt { .. }
            | Op::CheckNumber
            | Op::CheckTy(_)
            | Op::CheckShape(_)
            | Op::CheckWord(_)
            | Op::CheckCode(_)
            | Op::Guard(_)
            | Op::CheckIndex
            | Op::CheckRuntime32(..)
            | Op::CheckRuntime8(..)
            | Op::CheckHeader(..)
            | Op::Exit
            | Op::IntChecked(_)
            | Op::IntDivExact
            | Op::Store(..)
            | Op::StoreIndexed(..)
            | Op::StoreImm32(..)
            | Op::PutShared(_)
            | Op::StepTable { .. }
            | Op::CallHelper(..)
            | Op::CallTest(..)
            | Op::CallJs(_)
            | Op::CheckTail(_)
            | Op::TailCallJs(_)
            | Op::TailCallAny
            | Op::PushFrames(_)
            | Op::PopFrames(_)
            | Op::Return
            | Op::Fuel => true,
            Op::CallLeaf(leaf) => !leaf.pure,
            _ => false,
        }
    }
    /// The result depends on the operands only.
    pub fn is_pure(&self) -> bool {
        match self {
            Op::Box
            | Op::UnboxInt
            | Op::ToF64
            | Op::UnboxBool
            | Op::TruncF64
            | Op::U32ToF64
            | Op::BoolToInt
            | Op::Low32
            | Op::ClampU8
            | Op::FromSwapped(_)
            | Op::ToSwapped(_)
            | Op::ObjectOr
            | Op::AddRaw(_)
            | Op::Int(_)
            | Op::IntMod
            | Op::Float(_)
            | Op::FloatFn(_)
            | Op::IntMin
            | Op::IntMax
            | Op::FloatMin
            | Op::FloatMax
            | Op::Cmp(_)
            | Op::CmpWord(_)
            | Op::CmpFloat(_)
            | Op::IsTy(_)
            | Op::Not
            | Op::CharCode
            | Op::CharString
            | Op::PureLeaf(_)
            | Op::Const(_) => true,
            Op::CallLeaf(leaf) => leaf.pure,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Inst {
    pub op: Op,
    pub args: Args,
    pub res: V,
    pub state: Option<S>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Term {
    /// Not yet known.
    None,
    Jump(B),
    /// If the boolean holds the first, else the second.
    Branch(V, B, B),
    /// Ends in an instruction that never goes on.
    Stop,
}

#[derive(Debug, Clone)]
pub struct Block {
    /// Phis first.
    pub insts: Vec<Inst>,
    pub term: Term,
    /// In the order of phi arguments.
    pub preds: Vec<B>,
    /// Rarely reached; placed after the rest.
    pub cold: bool,
    pub loop_depth: u8,
}

#[derive(Debug, Clone)]
pub struct State {
    /// The inlined activation it is in; 0 is the function itself.
    pub context: u32,
    /// The instruction the interpreter goes on with there.
    pub pc: u32,
    /// Frame registers that memory does not hold, relative to the base of the
    /// outermost frame.
    pub regs: Vec<(i32, V)>,
    /// For the verifier: registers that memory is thought to hold.
    pub clean: Vec<(i32, V)>,
    /// Fields of cells that have not been allocated, which `regs` or other
    /// such cells refer to: the cell, an offset and the word there.
    pub fields: Vec<(V, i32, V)>,
    /// Which guess failed, for not making it again.
    pub reason: Reason,
}

/// A cell that exists only in states.
#[derive(Debug, Clone, Copy)]
pub struct Virtual {
    pub size: u32,
    pub header: u64,
}

/// Why code left. Each is remembered per instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Reason {
    /// A value had another type than seen before.
    Type = 1,
    Overflow = 2,
    Shape = 4,
    /// An index out of range, or a hole.
    Bounds = 8,
    /// Another function was called.
    Callee = 16,
    /// The instruction had never run.
    Unseen = 32,
    /// Something global changed, such as a prototype.
    Epoch = 64,
    /// A loop variable had another type when the loop was entered.
    LoopEntry = 128,
    /// Not a guess: this tier does not do the instruction.
    Unsupported = 0,
}

#[derive(Debug, Clone, Copy)]
pub struct ValueInfo {
    pub repr: Repr,
    pub ty: Ty,
    /// For `I32`: inclusive bounds.
    pub range: (i32, i32),
}

pub const FULL: (i32, i32) = (i32::MIN, i32::MAX);

#[derive(Debug, Default)]
pub struct Func {
    /// Block 0 is the entry.
    pub blocks: Vec<Block>,
    pub values: Vec<ValueInfo>,
    pub states: Vec<State>,
    /// Cells that are not allocated, by the value that stands for each.
    pub virtuals: HashMap<V, Virtual>,
    /// Addresses inside them.
    pub inner: HashMap<V, (V, i32)>,
}

impl Func {
    pub fn value(&mut self, repr: Repr, ty: Ty) -> V {
        // Other representations than words hold one type.
        let ty = match repr {
            Repr::Word => ty,
            Repr::I32 => Ty::INT,
            Repr::F64 => Ty::DOUBLE,
            Repr::Bool => Ty::BOOL,
            Repr::Raw => Ty::NONE,
        };
        self.values.push(ValueInfo {
            repr,
            ty,
            range: FULL,
        });
        self.values.len() as V - 1
    }
    pub fn block(&mut self, cold: bool, loop_depth: u8) -> B {
        self.blocks.push(Block {
            insts: Vec::new(),
            term: Term::None,
            preds: Vec::new(),
            cold,
            loop_depth,
        });
        self.blocks.len() as B - 1
    }
    pub fn repr(&self, v: V) -> Repr {
        self.values[v as usize].repr
    }
    pub fn ty(&self, v: V) -> Ty {
        self.values[v as usize].ty
    }
    /// Values that must be somewhere for a state to be left at.
    pub fn state_values(&self, s: S) -> impl Iterator<Item = V> + '_ {
        let state = &self.states[s as usize];
        let regs = state.regs.iter().chain(&state.clean).map(|r| r.1);
        let all_real = self.virtuals.is_empty();
        regs.chain(state.fields.iter().map(|x| x.2))
            .filter(move |v| {
                all_real || !self.virtuals.contains_key(v) && !self.inner.contains_key(v)
            })
    }
    pub fn succs(&self, b: B) -> impl Iterator<Item = B> + use<> {
        let (x, y) = match self.blocks[b as usize].term {
            Term::Jump(t) => (Some(t), None),
            Term::Branch(_, t, e) => (Some(t), Some(e)),
            _ => (None, None),
        };
        x.into_iter().chain(y)
    }

    /// Blocks reachable from the entry, in reverse postorder.
    pub fn rpo(&self) -> Vec<B> {
        let mut seen = vec![false; self.blocks.len()];
        let mut order = Vec::with_capacity(self.blocks.len());
        let mut stack: Vec<(B, usize)> = vec![(0, 0)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, i) = *top;
            top.1 += 1;
            // The last successor first, so that the first one comes right
            // after its block in the result.
            let next = match (&self.blocks[b as usize].term, i) {
                (Term::Branch(_, _, no), 0) => Some(*no),
                (Term::Branch(_, yes, _), 1) => Some(*yes),
                (Term::Jump(to), 0) => Some(*to),
                _ => None,
            };
            match next {
                Some(s) => {
                    if !std::mem::replace(&mut seen[s as usize], true) {
                        stack.push((s, 0));
                    }
                }
                None => {
                    order.push(b);
                    stack.pop();
                }
            }
        }
        order.reverse();
        order
    }
}

impl std::fmt::Display for Func {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for b in self.rpo() {
            let block = &self.blocks[b as usize];
            let cold = if block.cold { " cold" } else { "" };
            writeln!(
                f,
                "b{b}: <- {:?} depth {}{cold}",
                block.preds, block.loop_depth
            )?;
            for inst in &block.insts {
                write!(f, "    ")?;
                if inst.res != NO_VALUE {
                    let info = self.values[inst.res as usize];
                    write!(f, "v{}:{:?}", inst.res, info.repr)?;
                    if info.repr == Repr::Word {
                        write!(f, "({:?})", info.ty)?;
                    } else if info.repr == Repr::I32 && info.range != FULL {
                        write!(f, "[{}..{}]", info.range.0, info.range.1)?;
                    }
                    write!(f, " = ")?;
                }
                write!(f, "{:?}", inst.op)?;
                inst.args.iter().try_for_each(|a| write!(f, " v{a}"))?;
                if let Some(s) = inst.state {
                    let s = &self.states[s as usize];
                    write!(f, "   @{}:{} {:?}", s.context, s.pc, s.regs)?;
                }
                writeln!(f)?;
            }
            writeln!(f, "    {:?}", block.term)?;
        }
        Ok(())
    }
}
