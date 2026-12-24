//! Array methods that go on as bytecode once their callback is hot.
//!
//! A method like `forEach` calls its callback from Rust, which costs more than
//! what most callbacks do. `hosted.js` has the same methods in JavaScript.
//! When compiled code calls one with a callback that has machine code, or the
//! Rust function finds itself running such a callback, a *copy* of that
//! JavaScript is made for this method and this callback and takes over. As
//! nothing else uses the copy, its feedback is about this callback alone, and
//! the optimizer builds it, with the callback, into the code of the caller.
//!
//! Nothing of this shows. The frame of a copy has the native function as its
//! callee and is left out of stack traces, as native functions are. Copies are
//! only used for arrays without holes at their end, which bounds the time spent
//! on what is not there.

use crate::builtins::array::callback::HOSTED;
use crate::builtins::array::has_default_species;
use crate::cell::{Kind, flag};
use crate::code::{Callees, Code, LoadedUnit, Source};
use crate::function::{js, native};
use crate::interp::{Frame, LINKAGE, frame_flag};
use crate::object::{Internal, Object};
use crate::runtime::{Result, Runtime, stack_address};
use crate::value::Value;
use opon_bytecode::isa::Op;
use opon_syntax::ParseOptions;
use opon_syntax::names::Names;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Method {
    ForEach,
    Map,
    Filter,
    Some,
    Every,
    Find,
    FindIndex,
    Reduce,
    FindLast,
    FindLastIndex,
    ReduceRight,
    Sort,
}

/// Parameters a copy has at most.
pub const MAX_PARAMS: usize = 6;

impl Method {
    /// All of them in order, with their names.
    const ALL: [(Method, &'static str); 12] = [
        (Method::ForEach, "forEach"),
        (Method::Map, "map"),
        (Method::Filter, "filter"),
        (Method::Some, "some"),
        (Method::Every, "every"),
        (Method::Find, "find"),
        (Method::FindIndex, "findIndex"),
        (Method::Reduce, "reduce"),
        (Method::FindLast, "findLast"),
        (Method::FindLastIndex, "findLastIndex"),
        (Method::ReduceRight, "reduceRight"),
        (Method::Sort, "sort"),
    ];
    const MAGIC: i32 = 0x0A77_0000;

    pub(crate) fn name(self) -> &'static str {
        Method::ALL[self as usize].1
    }
    /// What `Args::magic` of the native function is, by which it is known.
    pub(crate) fn magic(self) -> i32 {
        Method::MAGIC + self as i32
    }
    /// Which method a native function is, if calls of it can go to a copy.
    #[inline]
    pub fn of(f: Object) -> Option<Method> {
        let cell = native(f);
        let i = cell.magic.wrapping_sub(Method::MAGIC) as u32 as usize;
        // Other functions can have any number.
        HOSTED
            .get(i)
            .filter(|h| std::ptr::fn_addr_eq(cell.function, h.1))
            .map(|h| h.0)
    }
    /// The method that `n` is when it is made a number.
    #[inline]
    pub fn numbered(n: usize) -> Option<Method> {
        Method::ALL.get(n).map(|m| m.0)
    }
    /// Whether the result is a new array, which is the fifth argument.
    pub fn makes_array(self) -> bool {
        matches!(self, Method::Map | Method::Filter)
    }
}

/// What the code of a function has to do with this module.
#[derive(Default)]
pub struct Links {
    /// Copies made for this callback.
    copies: Vec<Internal<Code>>,
    /// Set if this is a copy itself.
    host: Option<Host>,
}

/// What a copy stands for.
#[derive(Clone, Copy)]
pub struct Host {
    pub method: Method,
    /// The native function.
    pub native: Object,
    pub callback: Internal<Code>,
}

impl Links {
    pub(crate) fn trace(&self, marker: &mut crate::heap::Marker) {
        self.copies.iter().for_each(|c| marker.mark(c.as_cell()));
        if let Some(host) = self.host {
            marker.value(host.native.into());
            marker.mark(host.callback.as_cell());
        }
    }
}

impl Code {
    /// What this is a copy for, if it is one.
    #[inline(always)]
    pub fn host(&self) -> Option<Host> {
        self.links.as_ref()?.host
    }
    #[inline(always)]
    pub fn is_hosted(&self) -> bool {
        self.host().is_some()
    }
}

/// The code of a callback that a copy can be made for.
#[inline]
pub fn callback_code(f: Value) -> Option<Internal<Code>> {
    let f = f.as_object()?;
    (f.kind() == Kind::Function && !f.has_flag(flag::CLASS)).then(|| js(f).code)
}

impl Runtime {
    /// The copy that there is of `native`, which is `method`, for a callback.
    pub fn find_copy(
        &self,
        method: Method,
        native: Object,
        callback: Internal<Code>,
    ) -> Option<Internal<Code>> {
        let copies = &callback.links.as_ref()?.copies;
        let wanted = |c: &&Internal<Code>| {
            c.host()
                .is_some_and(|h| h.method == method && h.native == native)
        };
        copies.iter().find(wanted).copied()
    }

    /// The same, made if there is none.
    pub fn hosted_copy(
        &mut self,
        method: Method,
        native_function: Object,
        mut callback: Internal<Code>,
    ) -> Internal<Code> {
        if let Some(copy) = self.find_copy(method, native_function, callback) {
            return copy;
        }
        let host = Host {
            method,
            native: native_function,
            callback,
        };
        // Nothing refers to the copy before the callback does.
        self.gc_off += 1;
        let copy = self.make_copy(host);
        callback.links.get_or_insert_default().copies.push(copy);
        self.gc_off -= 1;
        copy
    }

    #[cold]
    fn make_copy(&mut self, host: Host) -> Internal<Code> {
        let unit = self.hosted_unit();
        let name = host.method.name();
        let functions = &unit.unit.functions;
        let index = (0..functions.len())
            .position(|i| {
                let found = functions.head(i).name;
                found.is_some_and(|n| *unit.unit.names.get(n) == *name.as_bytes())
            })
            .expect("hosted.js has all of them");
        let realm = std::mem::replace(&mut self.realm, native(host.native).realm);
        let mut copy = self.make_code(&unit, index as u32);
        let ready = self.ready_code(copy);
        debug_assert!(ready.is_ok(), "these are never late");
        self.realm = realm;
        copy.links = Some(Box::new(Links {
            copies: Vec::new(),
            host: Some(host),
        }));
        // All they call is the callback.
        for i in 0..copy.instructions.len() {
            if copy.instructions[i].op() == Op::Call {
                copy.instructions[i + 1] = Callees::Closures(host.callback).encode();
            }
        }
        // Copies are made for what is hot.
        copy.heat = self.hot;
        copy
    }

    /// `hosted.js`, compiled when it is first needed.
    fn hosted_unit(&mut self) -> Rc<LoadedUnit> {
        if let Some(top) = self.hosted {
            return top.unit.clone();
        }
        let text = include_str!("hosted.js");
        let options = ParseOptions {
            strict: true,
            ..self.parse_options()
        };
        let mut names = Names::new();
        let program = opon_syntax::parse_wtf8(text.as_bytes(), &mut names, &options);
        let program = program.unwrap_or_else(|e| panic!("hosted.js: {}", e.message));
        let unit = opon_syntax::with_stack_for(program.depth, options.max_stack, move || {
            opon_bytecode::compile::compile_hosted(&program, &mut names)
        });
        let unit = unit
            .expect("it is not deep")
            .unwrap_or_else(|e| panic!("hosted.js: {}", e.message));
        let source = Source::new("<anonymous>", text.as_bytes());
        let top = self.load_unit(unit, source, Value::UNDEFINED);
        self.hosted = Some(top);
        top.unit.clone()
    }

    /// Whether a copy can do what `method`, called on `this` with `argc`
    /// arguments, is about to do.
    #[inline]
    pub(crate) fn can_host(&self, method: Method, this: Value, argc: usize) -> bool {
        let Some(o) = this.as_object() else {
            return false;
        };
        let elements = o.elements();
        o.is_array_kind()
            && !o.is_sparse()
            && o.array_length() as usize == elements.len()
            && argc > 0
            && match method {
                Method::Map | Method::Filter => has_default_species(self, o),
                Method::Reduce if argc == 1 => elements.first().is_some_and(|v| !v.is_empty()),
                Method::ReduceRight if argc == 1 => elements.last().is_some_and(|v| !v.is_empty()),
                Method::Sort => false,
                _ => true,
            }
    }

    /// The new array that a copy fills.
    pub(crate) fn hosted_list(&mut self, method: Method, length: usize) -> Object {
        self.new_array_with_room(if method == Method::Map { length } else { 0 })
    }

    /// Finds the copy for a call of a native function by compiled code, and
    /// completes its arguments. `None` if the call is none for a copy.
    ///
    /// # Safety
    /// `window` holds callee, `this` and `argc` arguments, and nothing needs
    /// the registers above it.
    #[inline]
    pub(crate) unsafe fn hosted_call(
        &mut self,
        window: *mut Value,
        argc: usize,
    ) -> Option<Internal<Code>> {
        // SAFETY: by the contract; room for the arguments is checked.
        unsafe {
            let f = (*window).as_object()?;
            let method = Method::of(f)?;
            // What it makes and looks at is that of its own realm.
            if native(f).realm != self.realm {
                return None;
            }
            let this = *window.add(1);
            let args = window.add(LINKAGE);
            if argc == 0 || !self.can_host(method, this, argc) {
                return None;
            }
            let callback = callback_code(*args)?;
            if callback.native.is_null() || args.add(MAX_PARAMS) >= self.top_limit {
                return None;
            }
            let copy = self.hosted_copy(method, f, callback);
            let o = this.as_object()?;
            let mut start = 0;
            if argc == 1 {
                let first = match method {
                    Method::Reduce => o.elements().first(),
                    Method::ReduceRight => o.elements().last(),
                    _ => None,
                };
                *args.add(1) = first.copied().unwrap_or(Value::UNDEFINED);
                start = first.is_some() as i32;
            }
            let length = o.array_length();
            if method.makes_array() {
                *args.add(4) = self.hosted_list(method, length as usize).into();
            }
            *args.add(2) = Value::int(start);
            *args.add(3) = Value::int(length as i32);
            Some(copy)
        }
    }

    /// Pushes the frame of a copy, whose arguments, all of them, are at `base`.
    ///
    /// # Safety
    /// As `enter_function`.
    #[inline]
    pub(crate) unsafe fn enter_copy(
        &mut self,
        mut code: Internal<Code>,
        base: *mut Value,
        result: u32,
        flags: u32,
    ) -> Result<()> {
        // SAFETY: writes stay below the end of both regions, checked first.
        unsafe {
            let top = base.add(code.register_count as usize);
            let frame = self.frame.add(1);
            if top >= self.top_limit || frame >= self.frames_end {
                self.stack_overflow()?;
            }
            frame.write(Frame {
                code: Some(code),
                base,
                pc: code.instructions.as_ptr(),
                args: base,
                argc: code.param_count,
                result,
                flags,
                new_target: Value::UNDEFINED,
                coroutine: Value::EMPTY,
                native_pc: std::ptr::null(),
            });
            (*self.frame).native_pc = std::ptr::null();
            self.frame = frame;
            self.top = top;
            self.realm = code.realm;
            code.heat = code.heat.wrapping_add(1);
        }
        Ok(())
    }

    /// Runs a copy from Rust. `args` are all of its parameters.
    pub(crate) fn run_copy(
        &mut self,
        code: Internal<Code>,
        native_function: Object,
        this: Value,
        args: &[Value],
    ) -> Result {
        debug_assert_eq!(args.len(), code.param_count as usize);
        self.tick()?;
        let (top, realm) = (self.top, self.realm);
        // SAFETY: as `Caller::call`; the end of the region is checked before
        // anything is written.
        unsafe {
            if stack_address() < self.stack_limit || top.add(LINKAGE + MAX_PARAMS) >= self.top_limit
            {
                self.stack_overflow()?;
            }
            *top = native_function.into();
            *top.add(1) = this;
            let base = top.add(LINKAGE);
            base.copy_from_nonoverlapping(args.as_ptr(), args.len());
            self.enter_copy(code, base, 0, frame_flag::ENTRY)?;
        }
        let result = self.run();
        self.top = top;
        self.realm = realm;
        result
    }
}
