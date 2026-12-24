//! Compiles a syntax tree to bytecode in one pass, after scope analysis.
//!
//! Registers are a stack: variables of open scopes at the bottom, temporaries
//! above. An expression is compiled into a register the caller chooses, or
//! into any register, in which case a variable is used where it lives.

mod class;
mod expr;
mod func;
mod pattern;
mod stmt;

use crate::functions::{Builder, Functions, LateFunction};
use crate::isa::*;
use crate::scope::{
    Outers, ScopeId, ScopeKind, ScopeTree, Variable, analyze, analyze_late, find_escapes,
};
use crate::unit::*;
use opon_syntax::ast::*;
use opon_syntax::late::Body;
use opon_syntax::names::{FxHashMap, KNOWN_COUNT, Name, Names, known};
use std::cell::RefCell;
use std::sync::Arc;

pub type Reg = u16;

#[derive(Debug)]
pub struct CompileError {
    pub message: &'static str,
    pub position: u32,
}
pub type Result<T> = std::result::Result<T, CompileError>;
const TOO_LARGE: CompileError = CompileError {
    message: "function is too large",
    position: 0,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    Script,
    Module,
    /// Eval code. `direct` when it sees the variables around the call, and
    /// `function` when that call is inside a function.
    Eval {
        direct: bool,
        function: bool,
    },
}

/// Encodings of special values, as `LoadSpecial` takes them.
pub(crate) const EMPTY: i32 = 0x00;
pub(crate) const NULL: i32 = 0x02;
pub(crate) const FALSE: i32 = 0x06;
pub(crate) const TRUE: i32 = 0x07;
pub(crate) const UNDEFINED: i32 = 0x0A;

/// The longest run of registers an instruction may name.
const MAX_REGISTERS: u16 = 60_000;

pub fn compile(program: &Program, names: &mut Names, kind: UnitKind) -> Result<Unit> {
    compile_in(program, names, kind, EvalSite::default(), None, false)
}

/// Compiles a script that is part of the engine. In it `$call(f, this, ...args)`
/// is a call, `$push(array, value)` appends to an array that no one else has
/// seen and `$hole(array)` appends a hole.
pub fn compile_hosted(program: &Program, names: &mut Names) -> Result<Unit> {
    let site = EvalSite::default();
    compile_in(program, names, UnitKind::Script, site, None, true)
}

/// Compiles the code of a direct eval, which may itself use eval with the
/// same rights as `site`.
pub fn compile_eval(program: &Program, names: &mut Names, site: EvalSite) -> Result<Unit> {
    let kind = UnitKind::Eval {
        direct: true,
        function: site.in_function,
    };
    compile_in(program, names, kind, site, None, false)
}

fn compile_in(
    program: &Program,
    names: &mut Names,
    kind: UnitKind,
    context: EvalSite,
    dynamic_name: Option<Name>,
    hosted: bool,
) -> Result<Unit> {
    let root = match kind {
        UnitKind::Script => ScopeKind::Script,
        UnitKind::Module => ScopeKind::Module,
        UnitKind::Eval { .. } => ScopeKind::Eval,
    };
    let tree = analyze(program, root, names);
    let mut compiler = Compiler {
        tree,
        names,
        functions: Builder::new(),
        kind,
        class_has_fields: false,
        module_functions: Vec::new(),
        context,
        dynamic_name,
        hosted,
    };
    let module = compiler.program(program)?;
    let Compiler {
        functions, tree, ..
    } = compiler;
    let functions = Functions::from(functions.finish().ok_or(TOO_LARGE)?);
    let late = (!program.left_out.is_empty()).then(|| {
        let mut outers = Outers::default();
        keep_scopes(
            functions.all_late(),
            &tree,
            &mut outers,
            FxHashMap::default(),
        );
        Box::new(LateUnit {
            outers: RefCell::new(outers),
            bodies: program.left_out.clone(),
            kind,
            source_kind: program.kind,
            typescript: program.typescript,
            transform_types: program.transform_types,
        })
    });
    // Functions that are compiled later may have new names.
    let names = match late {
        Some(_) => NameTable::Growing(RefCell::new(std::mem::take(names))),
        None => NameTable::Added(names.to_list(KNOWN_COUNT)),
    };
    let is_eval = matches!(kind, UnitKind::Eval { .. });
    Ok(Unit {
        functions,
        names,
        module,
        strict: program.strict,
        is_eval,
        late,
    })
}

/// What it takes to compile the functions of a unit that were left out. The
/// parser was told so with `ParseOptions::defer`.
#[derive(Debug)]
pub struct LateUnit {
    outers: RefCell<Outers>,
    bodies: Arc<[Body]>,
    kind: UnitKind,
    source_kind: SourceKind,
    typescript: bool,
    transform_types: bool,
}

/// Keeps the scopes around new late functions.
fn keep_scopes(
    functions: &[LateFunction],
    tree: &ScopeTree,
    outers: &mut Outers,
    mut known: FxHashMap<ScopeId, u32>,
) {
    for late in functions {
        let place = outers.keep(tree, late.outer.get(), &mut known);
        late.outer.set(place);
    }
}

impl Unit {
    /// Compiles function `i`, for which `Functions::is_late` holds, and returns
    /// it, as it is wanted right now. Its inner functions may be late again.
    /// `source` is the text the unit was compiled from, and `stack` how many
    /// bytes of native stack are left. `None` if that is not enough and there is
    /// no other.
    pub fn compile_late(
        &self,
        i: usize,
        source: &[u8],
        stack: usize,
    ) -> Option<Box<CompiledFunction>> {
        /// What another thread may use while this one waits for it.
        struct Lent<T>(T);
        // SAFETY: `with_stack_for` returns after the thread has ended, so that
        // never two of them use the unit.
        unsafe impl<T> Send for Lent<T> {}
        let depth = self.functions.late(i).expect("a late function").depth;
        let unit = Lent(self);
        opon_syntax::with_stack_for(depth, stack, move || {
            let unit = { unit };
            unit.0
                .compile_late_here(i, source, opon_syntax::stack_for(depth))
        })?
    }

    /// Compiles all functions that are still late.
    pub(crate) fn complete(&self, source: &[u8]) {
        let mut i = 0;
        while i < self.functions.len() {
            if self.functions.is_late(i) && self.compile_late(i, source, 128 << 10).is_none() {
                let message = "there is too little memory to compile it";
                self.functions.add_broken(i, message);
            }
            i += 1;
        }
    }

    fn compile_late_here(
        &self,
        i: usize,
        source: &[u8],
        max_stack: usize,
    ) -> Option<Box<CompiledFunction>> {
        let late = self.functions.late(i).expect("a late function");
        let (Some(unit), NameTable::Growing(names)) = (&self.late, &self.names) else {
            unreachable!("units with late functions have these")
        };
        let names = &mut *names.borrow_mut();
        let options = opon_syntax::ParseOptions {
            kind: unit.source_kind,
            typescript: unit.typescript,
            transform_types: unit.transform_types,
            defer: Some(find_escapes),
            max_stack,
            ..Default::default()
        };
        let parsed = opon_syntax::parse_late(source, names, &options, &unit.bodies, &late.resume);
        let f = match parsed {
            Ok(f) => f?,
            // It was read without errors before.
            Err(error) => return Some(self.functions.add_broken(i, &error.message)),
        };
        let mut outers = unit.outers.borrow_mut();
        let is_expression = late.resume.is_expression();
        let (tree, known) = analyze_late(&f, is_expression, &outers, late.outer.get(), names);
        let mut compiler = Compiler {
            tree,
            names,
            functions: Builder::numbered(i as u32, self.functions.len() as u32),
            kind: unit.kind,
            class_has_fields: false,
            module_functions: Vec::new(),
            context: EvalSite::default(),
            dynamic_name: None,
            hosted: false,
        };
        if let Err(error) = compiler.left_out(&f, late) {
            return Some(self.functions.add_broken(i, error.message));
        }
        let Compiler {
            mut functions,
            tree,
            ..
        } = compiler;
        let main = functions.main.take().expect("the first one");
        let Some(chunk) = functions.finish() else {
            return Some(self.functions.add_broken(i, TOO_LARGE.message));
        };
        let inner = self.functions.add(i, chunk);
        keep_scopes(inner, &tree, &mut outers, known);
        Some(main)
    }
}

/// Compiles the function made by a `Function` constructor. The unit's top
/// level returns the closure.
pub fn compile_function(mut function: Function, names: &mut Names) -> Result<Unit> {
    let span = function.span;
    let name = function.name.take();
    let expr = Expr {
        kind: ExprKind::Function(Box::new(function)),
        span,
    };
    let body = vec![Stmt {
        kind: StmtKind::Expr(expr),
        span,
    }];
    let program = Program {
        body,
        span,
        ..empty_program()
    };
    let kind = UnitKind::Eval {
        direct: false,
        function: false,
    };
    compile_in(&program, names, kind, EvalSite::default(), name, false)
}

/// A script without any code.
pub fn empty_program() -> Program {
    Program {
        kind: SourceKind::Script,
        strict: false,
        body: Vec::new(),
        has_top_level_await: false,
        module: ModuleInfo::default(),
        left_out: Arc::default(),
        typescript: false,
        transform_types: false,
        flags: FnFlags::default(),
        regexps: Vec::new(),
        depth: 0,
        span: Span::default(),
    }
}

struct Compiler<'n> {
    tree: ScopeTree,
    names: &'n mut Names,
    functions: Builder,
    kind: UnitKind,
    /// The class whose constructor is being compiled has fields.
    class_has_fields: bool,
    /// What eval calls at the top level may use.
    context: EvalSite,
    /// Name for the function a `Function` constructor makes. Unlike an
    /// expression's own name, it is not visible inside.
    dynamic_name: Option<Name>,
    /// See `compile_hosted`.
    hosted: bool,
    /// Module functions to create before evaluation: slot and function.
    module_functions: Vec<(u32, u32)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Label(u32);

#[derive(Default)]
struct LabelState {
    at: Option<u32>,
    uses: Vec<u32>,
}

/// Something a `break`, `continue` or `return` may have to deal with on its
/// way out.
enum Control {
    /// A statement `break` can leave: a loop, a switch or a labelled one.
    Target {
        labels: Vec<Name>,
        /// Unlabelled `break` finds it.
        plain: bool,
        break_to: Option<Label>,
        continue_to: Option<Label>,
    },
    /// An iterator to close.
    Iterator { base: Reg, is_async: bool },
    /// A `finally` block. Leaving goes through it: the exit's number goes to
    /// `kind` and a returned value to `value`.
    Finally {
        entry: Label,
        kind: Reg,
        value: Reg,
        exits: Vec<Exit>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Exit {
    Jump { to: Label, depth: usize },
    Return,
}

/// Completion kinds of a `finally` block. Exits are numbered from `FIRST_EXIT`.
mod completion {
    pub const THROW: i32 = 0;
    pub const NORMAL: i32 = 1;
    pub const FIRST_EXIT: i32 = 2;
}

/// Where a variable is.
#[derive(Clone, Copy, Debug)]
enum Place {
    Register {
        reg: Reg,
        check: bool,
    },
    Heap {
        scope: Reg,
        depth: u8,
        slot: u16,
        check: bool,
        import: bool,
    },
    Global,
    /// To be looked up by name at run time.
    Dynamic,
}

#[derive(Clone, Copy, Debug)]
struct Resolved {
    place: Place,
    kind: BindingKind,
    reassigned: bool,
}

#[derive(PartialEq, Eq, Hash)]
enum ConstKey {
    Number(u64),
    String(Name),
}

/// The function being compiled.
struct Fun<'c, 'n> {
    c: &'c mut Compiler<'n>,
    code: Vec<Instr>,
    constants: Vec<Constant>,
    const_index: FxHashMap<ConstKey, u32>,
    ic_keys: Vec<Name>,
    literals: Vec<Vec<Name>>,
    functions: Vec<u32>,
    handlers: Vec<Handler>,
    positions: Vec<(u32, u32)>,
    templates: Vec<TemplateStrings>,
    scope_names: Vec<ScopeNames>,
    eval_sites: Vec<EvalSite>,
    mapped_params: Vec<Option<u16>>,
    this_place: ThisPlace,
    strict_parts: Vec<(u32, u32)>,
    /// The last place a label was bound at.
    last_bound: u32,
    labels: Vec<LabelState>,
    controls: Vec<Control>,
    next: Reg,
    max: Reg,
    scope: ScopeId,
    /// This function's own outermost scope.
    root: ScopeId,
    /// Heap scopes open in this function, innermost last.
    heap_scopes: Vec<(ScopeId, Reg)>,
    /// Holds the scope the function was created in. Loaded by the first
    /// instruction, which is removed if nothing uses it.
    outer_scope: Reg,
    outer_scope_used: bool,
    /// Receives the completion value of a script or eval.
    completion: Option<Reg>,
    is_async: bool,
    is_generator: bool,
    strict: bool,
    /// Facts for eval calls inside this function.
    eval_context: EvalSite,
    position: u32,
    /// 16-bit offsets do not reach: use long jumps throughout.
    long_jumps: bool,
    overflowed: bool,
    /// Labels of the statement about to be compiled.
    pending_labels: Vec<Name>,
    /// The list `using` declarations add to.
    disposables: Option<Reg>,
    /// `return f()` may replace the frame.
    tail_calls: bool,
    /// Blocks around this whose `catch` is in this function: it needs the frame
    /// for as long as they run.
    caught: u32,
    /// The code reads a property called `arguments`, perhaps of the function
    /// itself, which then shows what it was called with.
    mentions_arguments: bool,
    /// A constructor must run field initialisers.
    has_fields: bool,
    error: Option<CompileError>,
}

impl<'c, 'n> Fun<'c, 'n> {
    fn new(c: &'c mut Compiler<'n>, root: ScopeId, params: Reg, long_jumps: bool) -> Self {
        let mut f = Fun {
            c,
            code: Vec::new(),
            constants: Vec::new(),
            const_index: FxHashMap::default(),
            ic_keys: Vec::new(),
            literals: Vec::new(),
            functions: Vec::new(),
            handlers: Vec::new(),
            positions: Vec::new(),
            templates: Vec::new(),
            scope_names: Vec::new(),
            eval_sites: Vec::new(),
            mapped_params: Vec::new(),
            this_place: ThisPlace::None,
            strict_parts: Vec::new(),
            last_bound: u32::MAX,
            labels: Vec::new(),
            controls: Vec::new(),
            next: params,
            max: params,
            scope: root,
            root,
            heap_scopes: Vec::new(),
            outer_scope: 0,
            outer_scope_used: false,
            completion: None,
            is_async: false,
            is_generator: false,
            strict: false,
            eval_context: EvalSite::default(),
            position: 0,
            long_jumps,
            overflowed: false,
            pending_labels: Vec::new(),
            disposables: None,
            tail_calls: false,
            caught: 0,
            mentions_arguments: false,
            has_fields: false,
            error: None,
        };
        f.outer_scope = f.alloc();
        f.emit(Op::LoadScope, 0, f.outer_scope, 0, 0);
        f
    }

    // --- Registers --------------------------------------------------------------

    fn alloc(&mut self) -> Reg {
        self.alloc_many(1)
    }
    fn alloc_many(&mut self, count: usize) -> Reg {
        let reg = self.next;
        if reg as usize + count > MAX_REGISTERS as usize {
            self.fail("function is too large");
            return 0;
        }
        self.next += count as Reg;
        self.max = self.max.max(self.next);
        reg
    }
    /// Frees every register from `mark` on.
    fn release(&mut self, mark: Reg) {
        debug_assert!(mark <= self.next);
        self.next = mark;
    }

    #[cold]
    fn fail(&mut self, message: &'static str) {
        let position = self.position;
        self.error.get_or_insert(CompileError { message, position });
    }

    // --- Emission -----------------------------------------------------------------

    fn push(&mut self, instr: Instr) -> usize {
        let at = self.code.len();
        if self.positions.last().is_none_or(|p| p.1 != self.position) {
            self.positions.push((at as u32, self.position));
        }
        self.code.push(instr);
        at
    }
    fn emit(&mut self, op: Op, x: u8, a: Reg, b: Reg, c: Reg) -> usize {
        self.push(Instr::abc(op, x, a, b, c))
    }
    /// An access to a private element, with a cache of its own.
    fn emit_private(&mut self, op: Op, x: u8, a: Reg, b: Reg, c: Reg) {
        self.emit(op, x, a, b, c);
        let ic = self.ic(known::this);
        if ic > i32::MAX as usize {
            self.fail("function is too large");
        }
        self.code.push(Instr::extra(ic as u32));
    }
    fn emit_imm(&mut self, op: Op, a: Reg, imm: i32) -> usize {
        self.push(Instr::a_imm(op, 0, a, imm))
    }
    fn emit_index(&mut self, op: Op, a: Reg, b: Reg, index: usize) -> usize {
        if index >= 1 << 24 {
            self.fail("function is too large");
        }
        self.push(Instr::ab_index(op, a, b, index as u32))
    }
    fn runtime(&mut self, f: RuntimeFn, dst: Reg, base: Reg, count: usize) {
        self.emit(Op::Runtime, f as u8, dst, base, count as u16);
    }
    fn mov(&mut self, dst: Reg, src: Reg) {
        if dst != src {
            self.emit(Op::Mov, 0, dst, src, 0);
        }
    }
    fn special(&mut self, dst: Reg, value: i32) {
        // Extend a run: `var a, b, c` clears its registers at once.
        let here = self.code.len() as u32;
        if let Some(last) = self.code.last_mut()
            && last.op() == Op::LoadSpecial
            && last.imm() == value
            && last.a() + last.x() as usize + 1 == dst as usize
            && last.x() < u8::MAX
            && self.last_bound != here
        {
            let (a, x) = (last.a() as Reg, last.x() + 1);
            *self.code.last_mut().unwrap() = Instr::a_imm(Op::LoadSpecial, x, a, value);
            return;
        }
        self.emit_imm(Op::LoadSpecial, dst, value);
    }

    fn constant(&mut self, constant: Constant) -> usize {
        /// Most functions have fewer, which are quicker searched than hashed.
        const SHORT: usize = 8;
        let key_of = |constant: &Constant| match constant {
            Constant::Number(n) => Some(ConstKey::Number(n.to_bits())),
            Constant::String(s) => Some(ConstKey::String(*s)),
            _ => None,
        };
        let next = self.constants.len();
        if let Some(key) = key_of(&constant) {
            let known = if next <= SHORT {
                let mut keys = self.constants.iter().map(key_of);
                keys.position(|k| k.as_ref() == Some(&key))
            } else {
                self.const_index.get(&key).map(|&i| i as usize)
            };
            if let Some(known) = known {
                return known;
            }
        }
        self.constants.push(constant);
        // The index begins with the first one too many.
        let first = if next < SHORT {
            next + 1
        } else if next == SHORT {
            0
        } else {
            next
        };
        for (i, constant) in self.constants.iter().enumerate().skip(first) {
            if let Some(key) = key_of(constant) {
                self.const_index.insert(key, i as u32);
            }
        }
        next
    }
    fn string(&mut self, name: Name) -> usize {
        self.constant(Constant::String(name))
    }
    fn load_string(&mut self, dst: Reg, name: Name) {
        let k = self.string(name);
        self.emit_imm(Op::LoadConst, dst, k as i32);
    }
    fn load_number(&mut self, dst: Reg, n: f64) {
        let i = n as i32;
        if i as f64 == n && (i != 0 || n.is_sign_positive()) {
            self.emit_imm(Op::LoadInt, dst, i);
        } else {
            let k = self.constant(Constant::Number(n));
            self.emit_imm(Op::LoadConst, dst, k as i32);
        }
    }
    fn load_int(&mut self, dst: Reg, n: i32) {
        self.emit_imm(Op::LoadInt, dst, n);
    }

    /// A new inline cache for a property or global called `name`.
    fn ic(&mut self, name: Name) -> usize {
        self.ic_keys.push(name);
        self.ic_keys.len() - 1
    }

    fn throw_error(&mut self, kind: ErrorType, message: &str) {
        let name = self.c.names.intern(message);
        let k = self.string(name);
        self.emit_imm(Op::ThrowError, kind as Reg, k as i32);
    }

    // --- Labels ---------------------------------------------------------------------

    fn label(&mut self) -> Label {
        self.labels.push(LabelState::default());
        Label(self.labels.len() as u32 - 1)
    }
    fn label_here(&mut self) -> Label {
        let label = self.label();
        self.bind(label);
        label
    }
    fn bind(&mut self, label: Label) {
        let here = self.code.len() as u32;
        let state = &mut self.labels[label.0 as usize];
        debug_assert!(state.at.is_none());
        state.at = Some(here);
        self.last_bound = here;
        for at in std::mem::take(&mut state.uses) {
            self.patch(at as usize, here);
        }
    }
    fn patch(&mut self, at: usize, target: u32) {
        let offset = target as i32 - at as i32 - 1;
        let instr = &mut self.code[at];
        if instr.op().jumps_by_c() {
            if i16::try_from(offset).is_err() {
                self.overflowed = true;
            }
            *instr = Instr(instr.0 & !(0xFFFF << 48) | (offset as i16 as u16 as u64) << 48);
        } else {
            *instr = Instr(instr.0 & 0xFFFF_FFFF | (offset as u32 as u64) << 32);
        }
    }
    /// Makes the instruction at `at` jump to `label`.
    fn link(&mut self, at: usize, label: Label) {
        match self.labels[label.0 as usize].at {
            Some(target) => self.patch(at, target),
            None => self.labels[label.0 as usize].uses.push(at as u32),
        }
    }
    fn jump(&mut self, label: Label) {
        let at = self.emit_imm(Op::Jmp, 0, 0);
        self.link(at, label);
    }
    fn jump_if(&mut self, op: Op, reg: Reg, label: Label) {
        debug_assert!(op.jumps_by_imm());
        let at = self.emit_imm(op, reg, 0);
        self.link(at, label);
    }
    /// An instruction with a 16-bit jump offset.
    fn jump_short(&mut self, op: Op, a: Reg, b: Reg, label: Label) {
        debug_assert!(op.jumps_by_c());
        if !self.long_jumps {
            let at = self.emit(op, 0, a, b, 0);
            return self.link(at, label);
        }
        self.emit(op, 0, a, b, 1);
        self.emit_imm(Op::Jmp, 0, 1);
        self.jump(label);
    }

    /// Protects the code from `start` to here with a handler that starts at
    /// the next instruction, and emits the `Catch`.
    fn handler(&mut self, start: usize, exception: Reg) {
        let end = self.code.len() as u32;
        self.handlers.push(Handler {
            start: start as u32,
            end,
            target: end,
        });
        self.emit(Op::Catch, 0, exception, 0, 0);
    }

    // --- Scopes ---------------------------------------------------------------------

    fn scope_data(&self, id: ScopeId) -> &crate::scope::Scope {
        &self.c.tree.scopes[id as usize]
    }

    /// The register with the innermost heap scope.
    fn scope_register(&mut self) -> Reg {
        match self.heap_scopes.last() {
            Some(&(_, reg)) => reg,
            None => {
                self.outer_scope_used = true;
                self.outer_scope
            }
        }
    }

    /// Opens the scope of a node, if it has one. Returns what `close_scope`
    /// needs.
    fn open_scope<T>(&mut self, node: &T, part: u8) -> Option<(ScopeId, Reg)> {
        let id = self.c.tree.of(node, part)?;
        Some(self.enter_scope(id))
    }
    fn enter_scope(&mut self, id: ScopeId) -> (ScopeId, Reg) {
        let saved = (self.scope, self.next);
        self.scope = id;
        self.place_variables(id, &[]);
        saved
    }

    /// Creates the heap scope and assigns registers. Variables in `placed`
    /// have a register already.
    fn place_variables(&mut self, id: ScopeId, placed: &[(Name, Reg)]) {
        let scope = &self.c.tree.scopes[id as usize];
        if scope.is_heap() && scope.kind != ScopeKind::With {
            let slots = scope.heap_slots;
            let names = scope.dynamic.then(|| ScopeNames {
                names: scope
                    .vars
                    .iter()
                    .map(|v| {
                        // What sloppy eval code declares with `var` is not
                        // here but outside; the slot stays unused.
                        let outside =
                            scope.kind == ScopeKind::Eval && !scope.strict && !v.kind.is_lexical();
                        (if outside { known::empty } else { v.name }, v.kind)
                    })
                    .collect(),
                is_var_scope: scope.extensible,
                params_only: scope.params_only,
            });
            let empty = scope.vars.iter().any(|v| v.captured && v.kind.is_lexical());
            let parent = self.scope_register();
            let reg = self.alloc();
            self.emit(Op::NewScope, empty as u8, reg, parent, slots);
            let index = match names {
                Some(names) => {
                    self.scope_names.push(names);
                    self.scope_names.len() as u32 - 1
                }
                None => u32::MAX,
            };
            self.code.push(Instr::extra(index));
            self.heap_scopes.push((id, reg));
            if empty {
                // Everything else in the scope starts undefined.
                let others: Vec<u16> = self.c.tree.scopes[id as usize]
                    .vars
                    .iter()
                    .filter(|v| v.captured && !v.kind.is_lexical())
                    .map(|v| v.slot)
                    .collect();
                if !others.is_empty() {
                    let tmp = self.alloc();
                    self.special(tmp, UNDEFINED);
                    others.iter().for_each(|&s| {
                        self.emit(Op::PutScoped, 0, tmp, reg, s);
                    });
                    self.release(tmp);
                }
            }
        }
        for i in 0..self.scope_data(id).vars.len() {
            let var = &self.scope_data(id).vars[i];
            if var.captured {
                continue;
            }
            if let Some(&(_, reg)) = placed.iter().find(|p| p.0 == var.name) {
                self.c.tree.scopes[id as usize].vars[i].slot = reg;
                continue;
            }
            let start = match var {
                v if v.kind.is_lexical() => v.early.then_some(EMPTY),
                // Set right after the scope opens, always before any read.
                v if v.kind == BindingKind::Function => None,
                _ => Some(UNDEFINED),
            };
            let reg = self.alloc();
            self.c.tree.scopes[id as usize].vars[i].slot = reg;
            if let Some(value) = start {
                self.special(reg, value);
            }
        }
    }

    fn close_scope(&mut self, opened: Option<(ScopeId, Reg)>) {
        if let Some((outer, mark)) = opened {
            if self.heap_scopes.last().is_some_and(|s| s.0 == self.scope) {
                self.heap_scopes.pop();
            }
            self.scope = outer;
            self.release(mark);
        }
    }

    /// Gives a loop's variables a fresh copy for the next iteration, when
    /// closures may have captured the current one.
    fn copy_scope(&mut self) {
        if let Some(&(id, reg)) = self.heap_scopes.last()
            && id == self.scope
        {
            self.emit(Op::CopyScope, 0, reg, reg, 0);
        }
    }

    // --- Variables ------------------------------------------------------------------

    fn is_hidden(&self, name: Name) -> bool {
        let hidden = self.c.tree.hidden;
        name == known::this
            || name == known::new_target
            || name == hidden.home
            || name == hidden.callee
            || self.c.names.wtf8(name).first() == Some(&b'#')
            || self.c.names.wtf8(name).first() == Some(&b'*') && name != known::star_default
    }

    /// Finds the variable a name refers to, from source offset `at`.
    fn resolve(&mut self, name: Name, at: u32) -> Resolved {
        let mut dynamic = false;
        let mut depth = 0usize;
        // Past this function's outermost scope?
        let mut outside = false;
        let mut next = Some(self.scope);
        while let Some(id) = next {
            let scope = &self.c.tree.scopes[id as usize];
            // What a script or a sloppy eval declares with `var` lives outside.
            let escapes = |v: &Variable| {
                scope.kind == ScopeKind::Script
                    || scope.kind == ScopeKind::Eval && !scope.strict && !v.kind.is_lexical()
            };
            if let Some(var) = scope.find(name)
                && !escapes(var)
            {
                let (kind, reassigned) = (var.kind, var.reassigned);
                if dynamic && !self.is_hidden(name) {
                    return Resolved {
                        place: Place::Dynamic,
                        kind,
                        reassigned,
                    };
                }
                let lexical = kind.is_lexical() || kind == BindingKind::Param && var.ready_at > 0;
                let check = lexical && (outside || at < var.ready_at) && var.early;
                if !var.captured {
                    debug_assert!(!outside, "uncaptured variable used by a closure");
                    let place = Place::Register {
                        reg: var.slot,
                        check,
                    };
                    return Resolved {
                        place,
                        kind,
                        reassigned,
                    };
                }
                let slot = var.slot;
                let reg = match self.heap_scopes.iter().rev().find(|s| s.0 == id) {
                    Some(&(_, reg)) => {
                        depth = 0;
                        reg
                    }
                    None => {
                        self.outer_scope_used = true;
                        self.outer_scope
                    }
                };
                let import = kind == BindingKind::Import;
                let (scope, depth) = self.reach(reg, depth);
                let place = Place::Heap {
                    scope,
                    depth,
                    slot,
                    check,
                    import,
                };
                return Resolved {
                    place,
                    kind,
                    reassigned,
                };
            }
            dynamic |= scope.kind == ScopeKind::With || scope.extensible;
            // Everything between the innermost open heap scope and the outside
            // is reached from the function's own scope register.
            if outside && scope.is_heap() {
                depth += 1;
            }
            if id == self.root {
                outside = true;
            }
            next = scope.parent;
        }
        let place = match self.c.kind {
            UnitKind::Eval { direct: true, .. } => Place::Dynamic,
            _ if dynamic && !self.is_hidden(name) => Place::Dynamic,
            _ => Place::Global,
        };
        Resolved {
            place,
            kind: BindingKind::Var,
            reassigned: true,
        }
    }

    /// Brings a scope within the 8-bit depth of the access instructions.
    fn reach(&mut self, mut scope: Reg, mut depth: usize) -> (Reg, u8) {
        if depth > u8::MAX as usize {
            let reg = self.alloc();
            self.emit(Op::ScopeUp, 0, reg, scope, depth as u16);
            (scope, depth) = (reg, 0);
        }
        (scope, depth as u8)
    }

    fn check_init(&mut self, reg: Reg, name: Name) {
        let k = self.string(name);
        self.emit_imm(Op::CheckInit, reg, k as i32);
    }

    fn load_name(&mut self, name: Name, dst: Reg, at: u32) {
        self.position = at;
        match self.resolve(name, at).place {
            Place::Register { reg, check } => {
                if check {
                    self.check_init(reg, name);
                }
                self.mov(dst, reg);
            }
            Place::Heap {
                scope,
                depth,
                slot,
                check,
                import,
            } => {
                let op = match (import, check) {
                    (true, _) => Op::GetImport,
                    (_, true) => Op::GetScopedCheck,
                    _ => Op::GetScoped,
                };
                self.emit(op, depth, dst, scope, slot);
                if op.has_extra() {
                    let k = self.string(name);
                    self.code.push(Instr::extra(k as u32));
                }
            }
            Place::Global => {
                if name == known::undefined {
                    return self.special(dst, UNDEFINED);
                }
                let ic = self.ic(name);
                self.emit_index(Op::GetGlobal, dst, 0, ic);
            }
            Place::Dynamic => self.dynamic(Op::GetDynamic, name, dst),
        }
    }

    fn dynamic(&mut self, op: Op, name: Name, a: Reg) {
        let scope = self.scope_register();
        let k = self.string(name);
        self.emit_index(op, a, scope, k);
    }

    /// Assigns an existing variable.
    fn store_name(&mut self, name: Name, src: Reg, at: u32) {
        self.store_name_from(name, src, at, at);
    }

    /// `store_name`, where the variable is looked at from `from`: that is
    /// `u32::MAX` if it is known to have its first value.
    fn store_name_from(&mut self, name: Name, src: Reg, at: u32, from: u32) {
        self.position = at;
        let var = self.resolve(name, from);
        // From inside another function a variable never looks initialised.
        let is_ready = from == u32::MAX;
        match var.kind {
            BindingKind::Const | BindingKind::Import if !matches!(var.place, Place::Dynamic) => {
                // Uninitialised wins over constant.
                let tmp = self.alloc();
                if matches!(
                    var.place,
                    Place::Register { check: true, .. } | Place::Heap { check: true, .. }
                ) {
                    self.load_name(name, tmp, at);
                }
                self.release(tmp);
                return self.throw_error(ErrorType::Type, "Assignment to constant variable.");
            }
            BindingKind::FunctionName if !matches!(var.place, Place::Dynamic) => {
                if self.strict {
                    self.throw_error(ErrorType::Type, "Assignment to constant variable.");
                }
                return;
            }
            _ => {}
        }
        match var.place {
            Place::Register { reg, check } => {
                if check && !is_ready {
                    self.check_init(reg, name);
                }
                self.mov(reg, src);
            }
            Place::Heap {
                scope,
                depth,
                slot,
                check,
                ..
            } => {
                if check && !is_ready {
                    let tmp = self.alloc();
                    self.load_name(name, tmp, at);
                    self.release(tmp);
                }
                self.emit(Op::PutScoped, depth, src, scope, slot);
            }
            Place::Global => {
                let ic = self.ic(name);
                self.emit_index(Op::PutGlobal, src, 0, ic);
            }
            Place::Dynamic => {
                let reference = self.alloc();
                self.dynamic(Op::ResolveDynamic, name, reference);
                self.put_resolved(name, reference, src);
                self.release(reference);
            }
        }
    }

    fn put_resolved(&mut self, name: Name, reference: Reg, src: Reg) {
        let k = self.string(name);
        self.emit_index(Op::PutResolved, src, reference, k);
    }

    /// Gives a declared variable its first value.
    fn init_name(&mut self, name: Name, src: Reg) {
        // Look at it from where it is certainly ready: no check wanted.
        let var = self.resolve(name, u32::MAX);
        match var.place {
            Place::Register { reg, .. } => self.mov(reg, src),
            Place::Heap {
                scope, depth, slot, ..
            } => {
                self.emit(Op::PutScoped, depth, src, scope, slot);
            }
            Place::Global => {
                let ic = self.ic(name);
                let lexical = self
                    .scope_data(0)
                    .find(name)
                    .is_some_and(|v| v.kind.is_lexical());
                let op = if lexical {
                    Op::InitGlobal
                } else {
                    Op::PutGlobal
                };
                self.emit_index(op, src, 0, ic);
            }
            Place::Dynamic => self.store_name(name, src, u32::MAX),
        }
    }

    /// The register a variable lives in, when it can be read there at once.
    fn direct_register(&mut self, name: Name, at: u32) -> Option<(Reg, bool)> {
        let var = self.resolve(name, at);
        match var.place {
            Place::Register { reg, check: false } => Some((reg, var.reassigned)),
            _ => None,
        }
    }

    // --- Finishing ------------------------------------------------------------------

    fn finish(mut self, info: FunctionInfo) -> Result<std::result::Result<CompiledFunction, ()>> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if self.overflowed {
            // The caller compiles it again with long jumps.
            return Ok(Err(()));
        }
        // `return c ? a : b` ends in a jump to the return: return at once. One
        // that may fail, or that a handler is near, stays where it is.
        if self.handlers.is_empty() && info.kind != FnKind::DerivedConstructor {
            for pc in 0..self.code.len() {
                let i = self.code[pc];
                if i.op() == Op::Jmp
                    && let Some(&to) = self.code.get((pc as i64 + 1 + i.imm() as i64) as usize)
                    && matches!(to.op(), Op::Ret | Op::RetUndefined)
                {
                    self.code[pc] = to;
                }
            }
        }
        if !self.outer_scope_used {
            // Jumps are relative, so only absolute positions change.
            self.code.remove(0);
            for h in &mut self.handlers {
                h.start -= 1;
                h.end -= 1;
                h.target -= 1;
            }
            self.positions
                .iter_mut()
                .for_each(|p| p.0 = p.0.saturating_sub(1));
            self.strict_parts
                .iter_mut()
                .for_each(|p| *p = (p.0 - 1, p.1 - 1));
        }
        Ok(Ok(CompiledFunction {
            name: info.name,
            kind: info.kind,
            flags: info.flags,
            param_count: info.param_count,
            length: info.length,
            register_count: self.max,
            code: self.code,
            constants: self.constants,
            ic_keys: self.ic_keys,
            literals: self.literals,
            functions: self.functions,
            handlers: self.handlers,
            positions: self.positions.into(),
            templates: self.templates,
            scope_names: self.scope_names,
            eval_sites: self.eval_sites,
            mapped_params: self.mapped_params,
            this_place: self.this_place,
            strict_parts: self.strict_parts,
            declarations: info.declarations,
            source: info.source,
        }))
    }
}

struct FunctionInfo {
    name: Option<Name>,
    kind: FnKind,
    flags: CodeFlags,
    param_count: u16,
    length: u32,
    declarations: Option<Declarations>,
    source: (u32, u32),
}
