//! From source text to running code: scripts, `eval` and the `Function`
//! constructors.

use crate::code::{Code, Source};
use crate::object::{Internal, Object};
use crate::props::Descriptor;
use crate::runtime::{Result, Runtime};
use crate::scope::Scope;
use crate::shape::attr;
use crate::string::{JsString, Text};
use crate::symbol::{Key, PropertyKey};
use crate::value::Value;
use opon_bytecode::compile::{UnitKind, compile, compile_eval, compile_function};
use opon_bytecode::scope::find_escapes;
use opon_bytecode::unit::Unit;
use opon_syntax::ast::{Program, SourceKind};
use opon_syntax::names::{Names, push_code_point};
use opon_syntax::{EvalContext, ParseOptions, SyntaxError, parse_function_wtf8, parse_wtf8};
use std::collections::HashSet;
use std::rc::Rc;

/// How a script is to be read.
#[derive(Clone, Debug, Default)]
pub struct ScriptOptions {
    pub typescript: bool,
    pub transform_types: bool,
    /// Treat the code as if it began with "use strict".
    pub strict: bool,
}

/// A string's text as the parser takes it.
pub fn to_wtf8(s: JsString) -> Vec<u8> {
    match s.text() {
        Text::Latin1(t) if t.is_ascii() => t.to_vec(),
        text => {
            let mut out = Vec::with_capacity(text.len());
            text.code_points()
                .for_each(|c| push_code_point(&mut out, c));
            out
        }
    }
}

impl Runtime {
    #[cold]
    pub fn throw_syntax_error<T>(&mut self, error: &SyntaxError, source: &Rc<Source>) -> Result<T> {
        let (line, column) = source.position(error.span.start);
        let object = self.new_error(crate::error::ErrorKind::Syntax, &error.message);
        // Where it is goes in front of the stack, as in QuickJS.
        if let Some(mut data) = object.data::<crate::error::ErrorData>() {
            data.position = Some(format!("{}:{line}:{column}", source.name));
            data.place = Some((source.clone(), error.span.start, error.span.end));
        }
        if error.kind == opon_syntax::ErrorKind::UnsupportedTypeScript {
            let code = self.string_value("ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX");
            self.define_builtin(object, "code", code, attr::ALL);
        }
        self.throw(object.into())
    }

    /// The defaults, with no more native stack than there is.
    pub(crate) fn parse_options(&self) -> ParseOptions {
        let defaults = ParseOptions::default();
        ParseOptions {
            max_stack: defaults.max_stack.min(self.stack_left()),
            ..defaults
        }
    }

    /// Compiles syntax of some depth, which `compile` also has to drop, with
    /// enough native stack for both.
    fn compile_nested<T: Send>(
        &mut self,
        depth: u32,
        compile: impl FnOnce() -> opon_bytecode::compile::Result<T> + Send,
    ) -> Result<T> {
        let left = self.parse_options().max_stack;
        match opon_syntax::with_stack_for(depth, left, compile) {
            Some(Ok(compiled)) => Ok(compiled),
            Some(Err(error)) => self.throw_syntax(error.message),
            None => self.throw_range("Maximum call stack size exceeded"),
        }
    }

    /// Checks the regular expression literals, whose errors are early ones.
    fn check_regexps(
        &mut self,
        program: &Program,
        names: &Names,
        source: &Rc<Source>,
    ) -> Result<()> {
        for literal in &program.regexps {
            let (pattern, flags) = (names.utf16(literal.pattern), names.utf16(literal.flags));
            let Some(message) = crate::builtins::regexp::check_literal(self, &pattern, &flags)
            else {
                continue;
            };
            let kind = opon_syntax::ErrorKind::Syntax;
            let error = SyntaxError {
                message,
                span: literal.span,
                kind,
            };
            return self.throw_syntax_error(&error, source);
        }
        Ok(())
    }

    /// A table of names, perhaps that of an earlier script.
    fn take_names(&mut self) -> Names {
        self.spare_names.take().unwrap_or_default()
    }
    /// Keeps a table of names for the next script.
    fn keep_names(&mut self, mut names: Names) {
        if names.recycle() {
            self.spare_names = Some(names);
        }
    }

    /// Parses and compiles top-level code.
    pub(crate) fn compile_source(
        &mut self,
        source: &Rc<Source>,
        options: &ParseOptions,
        kind: UnitKind,
    ) -> Result<Unit> {
        let mut names = self.take_names();
        let program = match parse_wtf8(&source.text, &mut names, options) {
            Ok(program) => program,
            Err(error) => return self.throw_syntax_error(&error, source),
        };
        self.check_regexps(&program, &names, source)?;
        let (unit, names) = self.compile_nested(program.depth, move || {
            let program = program;
            let unit = compile(&program, &mut names, kind)?;
            Ok((unit, names))
        })?;
        // If functions are compiled later, the unit has the names.
        self.keep_names(names);
        Ok(unit)
    }

    /// Compiles a script into the current realm.
    pub fn compile_script(
        &mut self,
        source: &Rc<Source>,
        options: &ScriptOptions,
    ) -> Result<Internal<Code>> {
        let parse = ParseOptions {
            kind: SourceKind::Script,
            typescript: options.typescript,
            transform_types: options.transform_types,
            strict: options.strict,
            defer: Some(find_escapes),
            ..self.parse_options()
        };
        let unit = self.compile_source(source, &parse, UnitKind::Script)?;
        // What `import()` in the script is relative to.
        let referrer = self.string_value(&source.name);
        Ok(self.load_unit(unit, source.clone(), referrer))
    }

    /// Compiles and runs a script. Returns its completion value.
    pub fn eval_script(&mut self, source: &Rc<Source>, options: &ScriptOptions) -> Result {
        self.enter(|rt| {
            let code = rt.compile_script(source, options)?;
            let this = rt.realm.global_this;
            rt.run_code(code, Value::NULL, this)
        })
    }

    #[cold]
    fn throw_eval_disabled<T>(&mut self) -> Result<T> {
        let message = "Code generation from strings disallowed for this context";
        self.throw_error(crate::error::ErrorKind::Eval, message)
    }

    /// `eval` other than as a direct call.
    pub fn indirect_eval(&mut self, value: Value) -> Result {
        let Some(s) = value.as_string() else {
            return Ok(value);
        };
        let source = Source::new("<eval>", to_wtf8(s));
        let unit = self.compile_eval(&source)?;
        self.run_eval(unit, source)
    }

    /// The first half of an indirect `eval`. Errors are those of the source.
    pub(crate) fn compile_eval(&mut self, source: &Rc<Source>) -> Result<Unit> {
        if self.realm.no_eval {
            return self.throw_eval_disabled();
        }
        let options = ParseOptions {
            kind: SourceKind::Script,
            defer: Some(find_escapes),
            ..self.parse_options()
        };
        let kind = UnitKind::Eval {
            direct: false,
            function: false,
        };
        self.compile_source(source, &options, kind)
    }

    /// The second half: runs the code in the current realm.
    pub(crate) fn run_eval(&mut self, unit: Unit, source: Rc<Source>) -> Result {
        let referrer = self.active_referrer();
        let code = self.load_unit(unit, source, referrer);
        let this = self.realm.global_this;
        self.run_code(code, Value::NULL, this)
    }

    /// A direct call of `eval`. `base` is the window of the calling frame.
    pub(crate) fn direct_eval(
        &mut self,
        caller: Internal<Code>,
        site: usize,
        base: *mut Value,
        args: &[Value],
    ) -> Result {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        let Some(s) = value.as_string() else {
            return Ok(value);
        };
        if self.realm.no_eval {
            return self.throw_eval_disabled();
        }
        let site = caller.function().eval_sites[site].clone();
        // SAFETY: the compiler named a register of the calling frame.
        let scope = unsafe { *base.add(site.scope as usize) };
        let mut names = self.take_names();
        let private_names = self
            .private_names_in(scope)
            .into_iter()
            .map(|n| names.intern_wtf8(&n))
            .collect();
        let options = ParseOptions {
            kind: SourceKind::Script,
            strict: site.strict,
            eval: Some(EvalContext {
                in_function: site.in_function,
                in_method: site.in_method,
                in_derived_constructor: site.in_derived_constructor,
                in_class_field_init: site.in_class_field_init,
                private_names,
            }),
            ..self.parse_options()
        };
        let source = Source::new("<eval>", to_wtf8(s));
        let program = match parse_wtf8(&source.text, &mut names, &options) {
            Ok(program) => program,
            Err(error) => return self.throw_syntax_error(&error, &source),
        };
        self.check_regexps(&program, &names, &source)?;
        let (unit, names) = self.compile_nested(program.depth, move || {
            let program = program;
            let unit = compile_eval(&program, &mut names, site)?;
            Ok((unit, names))
        })?;
        self.keep_names(names);
        let referrer = caller.unit.referrer.get();
        let code = self.load_unit(unit, source, referrer);
        let this = self.realm.global_this;
        self.run_code(code, scope, this)
    }

    /// Private names an eval in this scope may use, without their `#`.
    fn private_names_in(&mut self, scope: Value) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        // SAFETY: scope registers hold scopes or null.
        let mut next = scope.is_cell().then(|| unsafe { Scope::from_value(scope) });
        while let Some(scope) = next {
            if let Some(info) = self.names_in_scope(scope) {
                for (key, _) in &info.names {
                    // Of all names only theirs start like that.
                    if let Key::String(s) = key.get()
                        && s.text().get(0) == Some(b'#' as u16)
                    {
                        out.push(to_wtf8(s)[1..].to_vec());
                    }
                }
            }
            next = scope.parent();
        }
        out
    }

    /// `CreateDynamicFunction`, past converting the arguments.
    pub fn new_dynamic_function(
        &mut self,
        params: &[u8],
        body: &[u8],
        is_async: bool,
        is_generator: bool,
    ) -> Result<Object> {
        if self.realm.no_eval {
            return self.throw_eval_disabled();
        }
        let mut names = self.take_names();
        let parsed = parse_function_wtf8(
            params,
            body,
            is_async,
            is_generator,
            &mut names,
            &self.parse_options(),
        );
        let dynamic = match parsed {
            Ok(dynamic) => dynamic,
            Err(error) => {
                let source = Source::new("<anonymous>", Vec::new());
                return self.throw_syntax_error(&error, &source);
            }
        };
        let source = Source::new("<anonymous>", dynamic.source);
        let program = Program {
            regexps: dynamic.regexps,
            ..opon_bytecode::compile::empty_program()
        };
        self.check_regexps(&program, &names, &source)?;
        let (unit, names) = self.compile_nested(dynamic.depth, move || {
            let unit = compile_function(*dynamic.function, &mut names)?;
            Ok((unit, names))
        })?;
        self.keep_names(names);
        let referrer = self.active_referrer();
        let code = self.load_unit(unit, source, referrer);
        let this = self.realm.global_this;
        let f = self.run_code(code, Value::NULL, this)?;
        Ok(f.as_object().expect("the unit returns the function"))
    }

    // --- Declarations ---------------------------------------------------------------

    /// `GlobalDeclarationInstantiation`, and what sloppy indirect eval does.
    pub(crate) fn declare_globals(&mut self, code: Internal<Code>, scope: Value) -> Result<()> {
        let unit = code.unit.clone();
        let function = code.function();
        let declarations = function
            .declarations
            .as_ref()
            .expect("scripts have declarations");
        let (global, lexicals) = (self.realm.global, self.realm.lexicals);
        let is_eval = unit.unit.module.is_none() && self.is_eval_code(code);
        let keys = |rt: &mut Runtime, names: &[opon_syntax::names::Name]| {
            names.iter().map(|&n| unit.key(rt, n)).collect::<Vec<_>>()
        };
        let vars = keys(self, &declarations.vars);
        let annex_b = keys(self, &declarations.annex_b);
        let functions: Vec<(PropertyKey, u32)> = declarations
            .functions
            .iter()
            .map(|&(n, f)| (unit.key(self, n), f))
            .collect();
        let lexical: Vec<_> = declarations
            .lexical
            .iter()
            .map(|&(n, k)| (unit.key(self, n), k))
            .collect();

        for &(key, _) in &lexical {
            let taken = lexicals.shape(self).lookup(key).is_some() || self.is_var_name(key);
            let restricted = self
                .get_own_property(global, key)?
                .is_some_and(|p| !p.is_configurable());
            if taken || restricted {
                return self.throw_redeclared(key);
            }
        }
        for key in vars.iter().copied().chain(functions.iter().map(|f| f.0)) {
            if lexicals.shape(self).lookup(key).is_some() {
                return self.throw_redeclared(key);
            }
        }
        for &(key, _) in &functions {
            let ok = match self.get_own_property(global, key)? {
                None => self.is_extensible(global)?,
                Some(p) => {
                    p.is_configurable()
                        || p.accessor().is_none() && p.is_writable() && p.is_enumerable()
                }
            };
            if !ok {
                let message = format!("Cannot redeclare global function '{}'", key.display());
                return self.throw_type(&message);
            }
        }
        let mut creatable = Vec::new();
        let named: HashSet<PropertyKey> = match vars.is_empty() {
            true => HashSet::new(),
            false => functions.iter().map(|f| f.0).collect(),
        };
        for &key in &vars {
            if named.contains(&key) {
                continue;
            }
            if !self.has_own_property(global, key)? && !self.is_extensible(global)? {
                let message = format!("Cannot declare global variable '{}'", key.display());
                return self.throw_type(&message);
            }
            creatable.push(key);
        }
        for &key in &annex_b {
            let conflict = lexicals.shape(self).lookup(key).is_some();
            if !conflict && (self.has_own_property(global, key)? || self.is_extensible(global)?) {
                creatable.push(key);
            }
        }
        for (key, kind) in lexical {
            let constant = kind == opon_bytecode::unit::BindingKind::Const;
            let attrs = if constant { attr::NONE } else { attr::WRITABLE };
            // Global caches trust that nothing lexical hides a property.
            self.proto_epoch = self.proto_epoch.wrapping_add(1);
            self.add_slot(lexicals, key, Value::EMPTY, attrs);
        }
        let deletable = if is_eval { attr::CONFIGURABLE } else { 0 };
        for (key, index) in functions {
            let inner = self.code_of(&unit, code.functions[index as usize]);
            let f = self.new_closure(inner, scope);
            let configurable = self
                .get_own_property(global, key)?
                .is_none_or(|p| p.is_configurable());
            let desc = if configurable {
                Descriptor::data(f.into(), attr::WRITABLE | attr::ENUMERABLE | deletable)
            } else {
                Descriptor {
                    value: Some(f.into()),
                    ..Descriptor::default()
                }
            };
            self.define_or_throw(global, key, &desc)?;
            self.set(global, key, f.into())?;
            if !is_eval {
                self.note_var_name(key);
            }
        }
        for key in creatable {
            if !self.has_own_property(global, key)? {
                let attrs = attr::WRITABLE | attr::ENUMERABLE | deletable;
                let desc = Descriptor::data(Value::UNDEFINED, attrs);
                self.define_or_throw(global, key, &desc)?;
            }
            if !is_eval {
                self.note_var_name(key);
            }
        }
        Ok(())
    }

    fn is_eval_code(&self, code: Internal<Code>) -> bool {
        code.unit.unit.is_eval
    }

    /// Names declared with `var` or `function` by scripts, which a later
    /// script may not declare with `let` even if they are deletable.
    fn is_var_name(&self, key: PropertyKey) -> bool {
        self.realm.var_names.contains(&key)
    }
    fn note_var_name(&mut self, key: PropertyKey) {
        self.realm.var_names.insert(key);
    }

    #[cold]
    fn throw_redeclared<T>(&mut self, key: PropertyKey) -> Result<T> {
        let message = format!("Identifier '{}' has already been declared", key.display());
        self.throw_syntax(&message)
    }

    /// `EvalDeclarationInstantiation` for sloppy direct eval.
    pub(crate) fn declare_eval_vars(
        &mut self,
        code: Internal<Code>,
        own_scope: Value,
    ) -> Result<()> {
        // SAFETY: the frame of eval code runs a function, whose scope is the
        // one the call was made in.
        let outer = unsafe { crate::function::js((*self.frame).callee()).scope };
        let unit = code.unit.clone();
        let function = code.function();
        let declarations = function
            .declarations
            .as_ref()
            .expect("eval code has declarations");
        let mut names: Vec<(PropertyKey, bool)> = Vec::new();
        for &name in &declarations.vars {
            names.push((unit.key(self, name), false));
        }
        for &(name, _) in &declarations.functions {
            names.push((unit.key(self, name), false));
        }
        for &name in &declarations.annex_b {
            names.push((unit.key(self, name), true));
        }
        // Walk out to the scope that takes `var`, looking for conflicts.
        // SAFETY: scope registers hold scopes or null.
        let mut next = outer.is_cell().then(|| unsafe { Scope::from_value(outer) });
        let mut target = None;
        while let Some(scope) = next {
            if !scope.is_with()
                && let Some(info) = self.names_in_scope(scope)
            {
                let mut conflict = None;
                names.retain(|&(key, optional)| {
                    use opon_bytecode::unit::BindingKind::*;
                    let clash = info.names.iter().any(|n| {
                        n.0 == key
                            && (info.params_only
                                || matches!(n.1, Let | Const | Class)
                                || !info.is_var_scope && n.1 == Function)
                    });
                    if clash && !optional {
                        conflict = Some(key);
                    }
                    !clash || !optional
                });
                if let Some(key) = conflict {
                    return self.throw_redeclared(key);
                }
                if info.is_var_scope {
                    target = Some(info);
                    break;
                }
            }
            next = scope.parent();
        }
        let Some(mut info) = target else {
            return self.declare_globals(code, own_scope);
        };
        for &(key, _) in &names {
            if info.names.iter().any(|n| n.0 == key) {
                continue;
            }
            let added = match info.added {
                Some(added) => added,
                None => {
                    let added = self.new_object_with_proto(None);
                    info.added = Some(added);
                    added
                }
            };
            if self.ordinary_own_property(added, key).is_none() {
                self.put_own(added, key, Value::UNDEFINED, attr::ALL);
            }
        }
        for &(name, index) in &declarations.functions {
            let key = unit.key(self, name);
            let inner = self.code_of(&unit, code.functions[index as usize]);
            let f = self.new_closure(inner, own_scope);
            // SAFETY: `outer` is a scope, since one of its parents was found.
            let holder = self
                .resolve_var(unsafe { Scope::from_value(outer) }, key)
                .expect("the variable was just added");
            self.put_resolved(holder, key, f.into(), false)?;
        }
        Ok(())
    }

    /// Assigns a block function to the variable that the running eval code
    /// declared for it, unless that was left out for a conflict. A variable
    /// that has been deleted since comes back.
    pub(crate) fn assign_eval_var(&mut self, name: Value, value: Value) -> Result<()> {
        use opon_bytecode::unit::BindingKind::*;
        let key = self.to_property_key(name)?;
        // SAFETY: the newest frame runs a function, whose scope is a scope or
        // null.
        let mut next = unsafe {
            let scope = crate::function::js((*self.frame).callee()).scope;
            scope.is_cell().then(|| Scope::from_value(scope))
        };
        while let Some(scope) = next {
            if let Some(mut info) = self.names_in_scope(scope) {
                match info.names.iter().find(|n| n.0 == key).map(|n| n.1) {
                    Some(Let | Const | Class) => return Ok(()),
                    Some(_) if info.params_only => return Ok(()),
                    Some(Function) if !info.is_var_scope => return Ok(()),
                    Some(_) if info.is_var_scope => {
                        return self.put_resolved(scope.to_value(), key, value, false);
                    }
                    _ => {}
                }
                if info.is_var_scope {
                    let added = match info.added {
                        Some(added) => added,
                        None => self.new_object_with_proto(None),
                    };
                    info.added = Some(added);
                    self.put_own(added, key, value, attr::ALL);
                    return Ok(());
                }
            }
            next = scope.parent();
        }
        if self.realm.lexicals.shape(self).lookup(key).is_some() {
            return Ok(());
        }
        let global = self.realm.global;
        self.set_with_receiver(global, key, value, global.into())
            .map(drop)
    }

    /// Finds a variable in the nearest scope that takes `var`.
    fn resolve_var(&mut self, scope: Scope, key: PropertyKey) -> Option<Value> {
        let mut next = Some(scope);
        while let Some(scope) = next {
            if let Some(info) = self.names_in_scope(scope)
                && info.is_var_scope
            {
                if info.names.iter().any(|n| n.0 == key) {
                    return Some(scope.to_value());
                }
                return info.added.map(Value::from);
            }
            next = scope.parent();
        }
        Some(self.realm.global.into())
    }
}
