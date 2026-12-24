//! The abstract syntax tree shared by the parser and the bytecode compiler.
//!
//! TypeScript never reaches the tree: the parser recognises type syntax and
//! drops it. Parenthesised expressions are unwrapped, except where the
//! parentheses are observable; those cases are recorded as flags.

use crate::names::Name;

/// A half-open byte range in the source text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub const fn new(start: u32, end: u32) -> Span {
        Span { start, end }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Script,
    Module,
}

#[derive(Debug)]
pub struct Program {
    pub kind: SourceKind,
    pub strict: bool,
    pub body: Vec<Stmt>,
    /// The program itself contains `await` outside any function (modules only).
    pub has_top_level_await: bool,
    /// Import and export tables. Empty for scripts.
    pub module: ModuleInfo,
    /// Facts about the top-level code, as if it were a function body.
    pub flags: FnFlags,
    /// Every regular expression literal. The parser checks only their extent;
    /// an invalid pattern or flag is an early error for the caller to raise.
    pub regexps: Vec<RegExpLiteral>,
    /// How deeply its parts are nested: see `with_stack_for`.
    pub depth: u32,
    pub span: Span,
    pub typescript: bool,
    pub transform_types: bool,
    /// The function bodies that are missing, in order.
    pub left_out: std::sync::Arc<[crate::late::Body]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegExpLiteral {
    pub pattern: Name,
    pub flags: Name,
    pub span: Span,
}

#[derive(Debug, Default)]
pub struct ModuleInfo {
    /// Requested modules in source order, deduplicated by specifier,
    /// attributes and phase.
    pub requests: Vec<ModuleRequest>,
    pub imports: Vec<ImportEntry>,
    pub local_exports: Vec<LocalExport>,
    pub indirect_exports: Vec<IndirectExport>,
    /// `export * from "m"`: indexes into `requests`.
    pub star_exports: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRequest {
    pub specifier: Name,
    pub attributes: Vec<(Name, Name)>,
    pub phase: ImportPhase,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImportPhase {
    Evaluation,
    /// `import defer * as ns from "m"`
    Defer,
    /// `import source x from "m"`
    Source,
}

#[derive(Debug)]
pub struct ImportEntry {
    pub request: u32,
    pub import: ImportName,
    pub local: Name,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportName {
    Named(Name),
    Namespace,
    Source,
}

#[derive(Debug)]
pub struct LocalExport {
    pub local: Name,
    pub exported: Name,
    pub span: Span,
}

/// `export { a as b } from "m"` or `export * as b from "m"`, and an export of
/// a binding that was itself imported.
#[derive(Debug)]
pub struct IndirectExport {
    pub request: u32,
    pub import: ImportName,
    pub exported: Name,
    pub span: Span,
}

// ---------------------------------------------------------------------------
// Statements

#[derive(Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

/// Programs have many statements: what makes a kind large is in a box.
#[derive(Debug)]
pub enum StmtKind {
    Empty,
    Expr(Expr),
    Block(Block),
    Var(VarDecl),
    /// Function declaration, including `export function`. Anonymous
    /// `export default function` has the name `*default*`.
    Function(Box<Function>),
    /// Class declaration. Anonymous `export default class` binds `*default*`.
    Class(Box<Class>),
    If {
        test: Expr,
        then: Box<Stmt>,
        otherwise: Option<Box<Stmt>>,
    },
    For {
        init: Option<Box<ForInit>>,
        test: Option<Box<Expr>>,
        update: Option<Box<Expr>>,
        body: Box<Stmt>,
    },
    ForIn {
        left: Box<ForHead>,
        right: Expr,
        body: Box<Stmt>,
    },
    ForOf {
        left: Box<ForHead>,
        right: Expr,
        body: Box<Stmt>,
        is_await: bool,
    },
    While {
        test: Expr,
        body: Box<Stmt>,
    },
    DoWhile {
        body: Box<Stmt>,
        test: Expr,
    },
    Return(Option<Expr>),
    Break(Option<Name>),
    Continue(Option<Name>),
    Throw(Expr),
    Try {
        block: Block,
        /// The parameter pattern (absent for `catch {}`) and the body.
        handler: Option<Box<(Option<Pattern>, Block)>>,
        finalizer: Option<Box<Block>>,
    },
    Switch {
        discriminant: Expr,
        cases: Vec<SwitchCase>,
    },
    Labeled {
        label: Name,
        body: Box<Stmt>,
    },
    With {
        object: Expr,
        body: Box<Stmt>,
    },
    Debugger,
    /// `export default <expression>`: initialises the `*default*` binding.
    ExportDefault(Expr),
    /// `enum E { ... }` from TypeScript with `transform_types` on.
    TsEnum(Box<TsEnum>),
}

#[derive(Debug)]
pub struct Block {
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug)]
pub struct SwitchCase {
    /// `None` for `default:`.
    pub test: Option<Expr>,
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
    Using,
    AwaitUsing,
}

#[derive(Debug)]
pub struct VarDecl {
    pub kind: VarKind,
    pub decls: Vec<Declarator>,
}

#[derive(Debug)]
pub struct Declarator {
    pub target: Pattern,
    pub init: Option<Expr>,
    pub span: Span,
}

#[derive(Debug)]
pub enum ForInit {
    Var(VarDecl),
    Expr(Expr),
}

#[derive(Debug)]
pub enum ForHead {
    /// Exactly one declarator. It has an initialiser only for the Annex B form
    /// `for (var x = 1 in o)`.
    Var(VarDecl),
    /// An assignment target; patterns here hold arbitrary targets.
    Pattern(Pattern),
}

#[derive(Debug)]
pub struct TsEnum {
    pub name: Name,
    pub is_const: bool,
    pub members: Vec<(Name, Option<Expr>)>,
}

// ---------------------------------------------------------------------------
// Patterns

/// A binding pattern or, in assignments, an assignment target pattern.
#[derive(Debug)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug)]
pub enum PatternKind {
    Ident(Name),
    /// Any other assignment target (member, private member, or, in sloppy
    /// code, the Annex B call expression that throws when assigned).
    /// Never occurs in a binding pattern.
    Expr(Box<Expr>),
    Array {
        /// `None` is an elision.
        elements: Vec<Option<PatternElement>>,
        rest: Option<Box<Pattern>>,
    },
    Object {
        props: Vec<PatternProp>,
        rest: Option<Box<Pattern>>,
    },
}

#[derive(Debug)]
pub struct PatternElement {
    pub target: Pattern,
    pub default: Option<Expr>,
}

#[derive(Debug)]
pub struct PatternProp {
    pub key: PropKey,
    pub value: PatternElement,
}

// ---------------------------------------------------------------------------
// Expressions

#[derive(Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

/// Chains such as `a + b + c` and `a.b().c` nest to the left without limit,
/// so they are taken apart in a loop instead of by recursive drops.
impl Drop for Expr {
    fn drop(&mut self) {
        let Some(left) = self.kind.leftmost_child() else {
            return;
        };
        if left.kind.leftmost_child().is_none() {
            return;
        }
        let mut current = std::mem::take(left);
        while let Some(left) = current.kind.leftmost_child() {
            current = std::mem::take(left);
        }
    }
}

/// `null`, to leave behind when an expression is moved out of its place.
impl Default for Expr {
    fn default() -> Expr {
        Expr {
            kind: ExprKind::Null,
            span: Span::default(),
        }
    }
}

impl ExprKind {
    fn leftmost_child(&mut self) -> Option<&mut Expr> {
        match self {
            ExprKind::Binary { left, .. } | ExprKind::Logical { left, .. } => Some(left),
            ExprKind::Member { object, .. }
            | ExprKind::Index { object, .. }
            | ExprKind::PrivateMember { object, .. } => Some(object),
            ExprKind::Call { callee, .. } => Some(callee),
            ExprKind::TaggedTemplate { tag, .. } => Some(tag),
            ExprKind::OptionalChain(inner) | ExprKind::Paren(inner) => Some(inner),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum ExprKind {
    /// A reference to a binding, including `arguments`.
    Ident(Name),
    This,
    Null,
    Undefined, // only synthesised; source `undefined` is an `Ident`
    Bool(bool),
    Number(f64),
    String(Name),
    /// Decimal digits without the `n` suffix or separators.
    BigInt(Box<str>),
    RegExp {
        pattern: Name,
        flags: Name,
    },
    Template(Box<Template>),
    TaggedTemplate {
        tag: Box<Expr>,
        quasi: Box<Template>,
    },
    Array(Vec<ArrayElement>),
    Object(Vec<ObjectMember>),
    Function(Box<Function>),
    Class(Box<Class>),
    Unary {
        op: UnaryOp,
        arg: Box<Expr>,
    },
    Update {
        op: UpdateOp,
        prefix: bool,
        arg: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// `#x in object`
    PrivateIn {
        name: Name,
        right: Box<Expr>,
    },
    Logical {
        op: LogicalOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// `target = value`. `named` is set when `target` is an unparenthesised
    /// identifier, which is what names an anonymous function.
    Assign {
        target: Box<Pattern>,
        value: Box<Expr>,
        named: bool,
    },
    /// `target op= value`; the target is an identifier or member expression.
    AssignOp {
        op: BinaryOp,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    /// `target &&= value`, `||=`, `??=`. `named` as in `Assign`.
    AssignLogical {
        op: LogicalOp,
        target: Box<Expr>,
        value: Box<Expr>,
        named: bool,
    },
    Conditional {
        test: Box<Expr>,
        then: Box<Expr>,
        otherwise: Box<Expr>,
    },
    /// `callee(args)`. `optional` is set for `callee?.(args)`.
    Call {
        callee: Box<Expr>,
        args: Vec<Argument>,
        optional: bool,
        /// A direct `eval(...)`: the callee is the identifier
        /// `eval` and the call is not optional.
        direct_eval: bool,
    },
    New {
        callee: Box<Expr>,
        args: Vec<Argument>,
    },
    SuperCall(Vec<Argument>),
    /// `object.property`, or `object?.property` when `optional`.
    Member {
        object: Box<Expr>,
        property: Name,
        optional: bool,
    },
    /// `object[index]`
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
        optional: bool,
    },
    /// `object.#name`
    PrivateMember {
        object: Box<Expr>,
        name: Name,
        optional: bool,
    },
    SuperMember(Name),
    SuperIndex(Box<Expr>),
    /// The extent of an optional chain: a short circuit in any `optional` link
    /// inside makes this whole expression `undefined`.
    OptionalChain(Box<Expr>),
    Sequence(Vec<Expr>),
    /// `yield` / `yield* `
    Yield {
        arg: Option<Box<Expr>>,
        delegate: bool,
    },
    Await(Box<Expr>),
    /// `import(specifier, options)`
    ImportCall {
        phase: ImportPhase,
        specifier: Box<Expr>,
        options: Option<Box<Expr>>,
    },
    NewTarget,
    ImportMeta,
    /// Kept only where parentheses are observable: around an anonymous
    /// function/class/arrow, an identifier, or an optional chain.
    Paren(Box<Expr>),
}

#[derive(Debug)]
pub enum ArrayElement {
    Hole,
    Expr(Expr),
    Spread(Expr),
}

#[derive(Debug)]
pub enum Argument {
    Expr(Expr),
    Spread(Expr),
}

#[derive(Debug)]
pub struct Template {
    /// One more than `exprs`.
    pub quasis: Vec<TemplatePart>,
    pub exprs: Vec<Expr>,
}

#[derive(Debug)]
pub struct TemplatePart {
    /// `None` when a tagged template holds an invalid escape.
    pub cooked: Option<Name>,
    pub raw: Name,
}

#[derive(Debug)]
pub enum PropKey {
    /// An identifier or string name. A canonical array index string is still
    /// a `Name`; the compiler normalises it.
    Name(Name),
    Number(f64),
    BigInt(Box<str>),
    Computed(Box<Expr>),
    /// Classes only. The name excludes `#`.
    Private(Name),
}

#[derive(Debug)]
pub enum ObjectMember {
    Prop {
        key: PropKey,
        value: Expr,
        /// `{ a }`: a shorthand `__proto__` does not set the prototype.
        shorthand: bool,
    },
    Method {
        key: PropKey,
        kind: MethodKind,
        function: Box<Function>,
    },
    Spread(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Method,
    Get,
    Set,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Plus,
    Not,
    BitNot,
    Typeof,
    Void,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOp {
    Inc,
    Dec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Exp,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    InstanceOf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOp {
    And,
    Or,
    Coalesce,
}

// ---------------------------------------------------------------------------
// Functions and classes

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FnKind {
    /// Function declaration or expression.
    Normal,
    Arrow,
    /// Object or class method, not a constructor.
    Method,
    Getter,
    Setter,
    /// Constructor of a class without `extends`.
    ClassConstructor,
    /// Constructor of a class with `extends`.
    DerivedConstructor,
}

/// Facts the parser learns while reading a function body, so the compiler can
/// choose cheap code without another walk. A fact seen inside an arrow
/// function also applies to every enclosing arrow and to the first enclosing
/// non-arrow function (or the program), because those share the binding.
/// `uses_direct_eval` applies to every enclosing function.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FnFlags {
    pub uses_this: bool,
    /// The identifier `arguments` is referenced.
    pub uses_arguments: bool,
    /// `super.x`, `super[x]` or `super()`.
    pub uses_super: bool,
    pub uses_new_target: bool,
    /// Contains a direct `eval` call, here or in a nested function.
    pub uses_direct_eval: bool,
    /// Contains a `with` statement (this function's own body only).
    pub has_with: bool,
}

#[derive(Debug)]
pub struct Function {
    /// The declared or expression name. Methods have `None`; the compiler
    /// names them from the key.
    pub name: Option<Name>,
    pub kind: FnKind,
    pub is_async: bool,
    pub is_generator: bool,
    pub params: Params,
    /// An expression-bodied arrow is a single `Return` statement.
    pub body: Vec<Stmt>,
    pub strict: bool,
    pub flags: FnFlags,
    /// The exact text `Function.prototype.toString` returns. For a method it
    /// starts at the key (or `get`/`async`/`static`-less modifier).
    pub span: Span,
    /// The body including braces (or the arrow's expression).
    pub body_span: Span,
    /// The body was looked at and left out: see `parser::late`.
    pub late: Option<Box<crate::late::Late>>,
}

#[derive(Debug)]
pub struct Params {
    pub items: Vec<PatternElement>,
    pub rest: Option<Box<Pattern>>,
    /// Every parameter is a plain identifier: no default, rest or pattern.
    pub simple: bool,
    /// The `length` property: parameters before the first default or rest.
    pub length: u32,
}

#[derive(Debug)]
pub struct Class {
    pub name: Option<Name>,
    pub super_class: Option<Expr>,
    /// The explicit constructor, if any.
    pub constructor: Option<Box<Function>>,
    pub members: Vec<ClassMember>,
    pub decorators: Vec<Expr>,
    pub span: Span,
}

#[derive(Debug)]
pub struct ClassMember {
    pub is_static: bool,
    pub kind: ClassMemberKind,
    pub decorators: Vec<Expr>,
    pub span: Span,
}

#[derive(Debug)]
pub enum ClassMemberKind {
    Method {
        key: PropKey,
        kind: MethodKind,
        function: Box<Function>,
    },
    /// The initialiser is wrapped in a synthetic `FnKind::Method` function
    /// whose body is `return <init>`, because it has its own `this`,
    /// `arguments` early errors and variable scope.
    Field {
        key: PropKey,
        init: Option<Box<Function>>,
    },
    /// `accessor x = 1`
    Accessor {
        key: PropKey,
        init: Option<Box<Function>>,
    },
    /// `static { ... }`, wrapped in a synthetic `FnKind::Method` function.
    StaticBlock(Box<Function>),
}
