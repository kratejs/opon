//! What the compiler produces: code that refers to no runtime, so it can be
//! cached, serialized and loaded into any realm.

use crate::functions::{Functions, Head, Positions};
use crate::isa::Instr;
use opon_syntax::ast::{FnKind, ImportName, ImportPhase};
use opon_syntax::names::{KNOWN_COUNT, Name, NameList, Names, known_text};
use std::borrow::Cow;
use std::cell::RefCell;

#[derive(Debug)]
pub struct Unit {
    /// The top-level code is the first.
    pub functions: Functions,
    /// Text of every `Name` used, as WTF-8. Indexed by `Name`.
    pub names: NameTable,
    pub module: Option<ModuleRecord>,
    pub strict: bool,
    pub is_eval: bool,
    /// Some functions are compiled when they are first called.
    pub late: Option<Box<crate::compile::LateUnit>>,
}

/// Names by their numbers.
pub enum NameTable {
    Fixed(NameList),
    /// Without those that every table has.
    Added(NameList),
    /// More come with functions that are compiled later.
    Growing(RefCell<Names>),
}
impl std::fmt::Debug for NameTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = self
            .iter()
            .map(|n| String::from_utf8_lossy(&n).into_owned());
        f.debug_list().entries(names).finish()
    }
}
impl NameTable {
    pub fn get(&self, name: Name) -> Cow<'_, [u8]> {
        match self {
            NameTable::Fixed(list) => Cow::Borrowed(&list[name.0 as usize]),
            NameTable::Added(list) => Cow::Borrowed(match name.0 as usize {
                0..KNOWN_COUNT => known_text(name),
                i => &list[i - KNOWN_COUNT],
            }),
            NameTable::Growing(names) => Cow::Owned(names.borrow().wtf8(name).to_vec()),
        }
    }
    pub fn len(&self) -> usize {
        match self {
            NameTable::Fixed(list) => list.len(),
            NameTable::Added(list) => KNOWN_COUNT + list.len(),
            NameTable::Growing(names) => names.borrow().len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn iter(&self) -> impl Iterator<Item = Cow<'_, [u8]>> {
        (0..self.len() as u32).map(|i| self.get(Name(i)))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    Number(f64),
    String(Name),
    /// Decimal digits, perhaps with a minus sign.
    BigInt(Box<str>),
    /// Elements of an array literal that holds only primitives.
    Array(Vec<Constant>),
    Undefined,
    Null,
    Bool(bool),
    /// A string that is not one of the unit's names.
    Text(Box<str>),
    /// Offsets for the integers from `min` on. Zero means "not in the table".
    JumpTable {
        min: i32,
        offsets: Vec<i32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeFlags {
    pub strict: bool,
    pub is_async: bool,
    pub is_generator: bool,
    /// `[[Construct]]` exists.
    pub is_constructor: bool,
    /// Extra arguments must survive the call: `arguments` or a rest parameter.
    pub needs_arguments: bool,
}

#[derive(Debug)]
pub struct CompiledFunction {
    pub name: Option<Name>,
    pub kind: FnKind,
    pub flags: CodeFlags,
    /// Registers filled from arguments.
    pub param_count: u16,
    /// The `length` property.
    pub length: u32,
    pub register_count: u16,
    /// Not every function has them here: see `Functions::whole`.
    pub(crate) code: Vec<Instr>,
    pub constants: Vec<Constant>,
    /// Property names of the inline caches.
    pub ic_keys: Vec<Name>,
    /// Keys of object literals, for `NewObjectLiteral`. No duplicates, no
    /// array indexes, no `__proto__`.
    pub literals: Vec<Vec<Name>>,
    /// Indexes into the unit's functions.
    pub functions: Vec<u32>,
    pub handlers: Vec<Handler>,
    pub positions: Positions,
    pub templates: Vec<TemplateStrings>,
    pub scope_names: Vec<ScopeNames>,
    pub eval_sites: Vec<EvalSite>,
    /// For a mapped `arguments`: the scope slot of each parameter, or `None`
    /// for one hidden by a later parameter of the same name.
    pub mapped_params: Vec<Option<u16>>,
    /// Where a derived constructor keeps `this`.
    pub this_place: ThisPlace,
    /// Instructions of a sloppy function that belong to a class (its heritage
    /// and computed keys), which is strict code.
    pub strict_parts: Vec<(u32, u32)>,
    /// What a script or eval declares outside itself.
    pub declarations: Option<Declarations>,
    /// Byte range of the source text for `toString`.
    pub source: (u32, u32),
}

impl CompiledFunction {
    pub fn head(&self) -> Head {
        Head {
            name: self.name,
            kind: self.kind,
            flags: self.flags,
            param_count: self.param_count,
            length: self.length,
            register_count: self.register_count,
            source: self.source,
        }
    }
    /// A function that has nothing but a head.
    pub(crate) fn with_head(head: Head) -> CompiledFunction {
        CompiledFunction {
            name: head.name,
            kind: head.kind,
            flags: head.flags,
            param_count: head.param_count,
            length: head.length,
            register_count: head.register_count,
            code: Vec::new(),
            constants: Vec::new(),
            ic_keys: Vec::new(),
            literals: Vec::new(),
            functions: Vec::new(),
            handlers: Vec::new(),
            positions: Vec::new().into(),
            templates: Vec::new(),
            scope_names: Vec::new(),
            eval_sites: Vec::new(),
            mapped_params: Vec::new(),
            this_place: ThisPlace::None,
            strict_parts: Vec::new(),
            declarations: None,
            source: head.source,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThisPlace {
    /// Nothing names it, so `super()` was never called.
    #[default]
    None,
    Register(u16),
    /// A slot of the scope in a register.
    Scope(u16, u16),
}

/// `start..end` is protected by the code at `target`. Inner handlers come
/// first.
#[derive(Debug, Clone, Copy)]
pub struct Handler {
    pub start: u32,
    pub end: u32,
    pub target: u32,
}

#[derive(Debug, Clone)]
pub struct TemplateStrings {
    pub cooked: Vec<Option<Name>>,
    pub raw: Vec<Name>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingKind {
    Var,
    Let,
    Const,
    Class,
    Function,
    Param,
    /// The name of a function expression: assignments fail, silently in
    /// sloppy code.
    FunctionName,
    Import,
    CatchParam,
    PrivateName,
}

impl BindingKind {
    /// Reading it before its declaration has run is an error.
    pub fn is_lexical(self) -> bool {
        matches!(
            self,
            BindingKind::Let | BindingKind::Const | BindingKind::Class
        )
    }
}

/// The names in a scope that is searched at run time.
#[derive(Debug, Clone, Default)]
pub struct ScopeNames {
    /// Position is the slot.
    pub names: Vec<(Name, BindingKind)>,
    /// `var` in a sloppy direct eval below lands here.
    pub is_var_scope: bool,
    /// Parameters only: such a `var`, coming from a default, lies outside of
    /// them, so it may not have the name of one.
    pub params_only: bool,
}

/// What a direct eval call can see.
#[derive(Debug, Clone, Default)]
pub struct EvalSite {
    /// The register with the innermost scope.
    pub scope: u16,
    pub in_function: bool,
    pub in_method: bool,
    pub in_derived_constructor: bool,
    pub in_class_field_init: bool,
    pub in_parameters: bool,
    pub strict: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Declarations {
    pub lexical: Vec<(Name, BindingKind)>,
    /// Functions to instantiate: name and index into `functions`.
    pub functions: Vec<(Name, u32)>,
    pub vars: Vec<Name>,
    /// Annex B: block functions that also become a `var` when that causes no
    /// conflict.
    pub annex_b: Vec<Name>,
}
impl Declarations {
    pub fn is_empty(&self) -> bool {
        self.lexical.is_empty()
            && self.functions.is_empty()
            && self.vars.is_empty()
            && self.annex_b.is_empty()
    }
}

#[derive(Debug)]
pub struct ModuleRecord {
    pub requests: Vec<Request>,
    pub imports: Vec<Import>,
    /// Exported name and the module scope's slot.
    pub local_exports: Vec<(Name, u32)>,
    pub indirect_exports: Vec<(u32, ImportName, Name)>,
    pub star_exports: Vec<u32>,
    pub has_top_level_await: bool,
    /// Names and kinds of the module scope's slots.
    pub scope: ScopeNames,
    /// Functions to instantiate before evaluation: slot, function.
    pub functions: Vec<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub specifier: Name,
    pub attributes: Vec<(Name, Name)>,
    pub phase: ImportPhase,
}

#[derive(Debug, Clone, Copy)]
pub struct Import {
    pub request: u32,
    pub import: ImportName,
    pub slot: u32,
    pub position: u32,
}
