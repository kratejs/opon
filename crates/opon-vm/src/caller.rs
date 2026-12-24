//! Calls one function many times from Rust.

use crate::cell::{Kind, flag};
use crate::code::Code;
use crate::function::js;
use crate::interp::{LINKAGE, frame_flag};
use crate::object::{Internal, Object};
use crate::realm::Realm;
use crate::runtime::{Result, Runtime};
use crate::value::Value;

/// A callback, looked at once so that each call has little left to do. Keep it
/// in a local variable, like the function itself.
#[derive(Clone, Copy)]
pub(crate) struct Caller {
    f: Object,
    /// The code of an ordinary JavaScript function, whose frame can be written
    /// down without asking questions.
    code: Option<Internal<Code>>,
}

impl Caller {
    /// `f` is callable.
    pub fn new(f: Value) -> Caller {
        let f = f.as_object().expect("a function");
        let code = (f.kind() == Kind::Function && !f.has_flag(flag::CLASS))
            .then(|| js(f).code)
            .filter(|c| !(c.flags.needs_arguments || c.flags.is_async || c.flags.is_generator));
        Caller { f, code }
    }

    /// The function, for tracing. It keeps the code alive.
    pub fn function(&self) -> Value {
        self.f.into()
    }

    /// The function's code, if it is ordinary.
    pub fn code(&self) -> Option<Internal<Code>> {
        self.code
    }
    /// Whether that has machine code, which it gets when it is hot.
    #[inline(always)]
    pub fn is_compiled(&self) -> bool {
        self.code.is_some_and(|c| !c.native.is_null())
    }

    #[inline]
    pub fn call<const N: usize>(&self, rt: &mut Runtime, this: Value, args: [Value; N]) -> Result {
        let Some(mut code) = self.code else {
            return rt.call_object(self.f, this, &args, Value::UNDEFINED);
        };
        rt.tick()?;
        rt.ready_code(code)?;
        if code.flags.needs_arguments {
            // Which was not known before.
            return rt.call_object(self.f, this, &args, Value::UNDEFINED);
        }
        let (top, realm) = (rt.top, rt.realm);
        // SAFETY: as `Runtime::call_object` and `enter_function`: everything is
        // written below the ends of both regions, which are checked first.
        unsafe {
            let base = top.add(LINKAGE);
            let new_top = base.add(code.register_count as usize);
            let frame = rt.frame.add(1);
            // The native stack was looked at when the built-in that calls was
            // called itself, and the margin is for much more than one call.
            if new_top.add(N) >= rt.top_limit || frame >= rt.frames_end {
                // Which finds out what is wrong.
                return rt.call_object(self.f, this, &args, Value::UNDEFINED);
            }
            top.write(self.f.into());
            top.add(1).write(this);
            // More arguments than parameters are never looked at, so it does
            // not matter what overwrites them.
            (base as *mut [Value; N]).write(args);
            for i in N..code.param_count as usize {
                base.add(i).write(Value::UNDEFINED);
            }
            // Nothing looks at the other fields of such a function's frame:
            // compiled code leaves them out as well.
            (&raw mut (*frame).code).write(Some(code));
            (*frame).base = base;
            (*frame).pc = code.instructions.as_ptr();
            (*frame).result = 0;
            (*frame).flags = frame_flag::ENTRY;
            (*frame).native_pc = std::ptr::null();
            (*rt.frame).native_pc = std::ptr::null();
            rt.frame = frame;
            rt.top = new_top;
            rt.realm = code.realm;
            code.heat = code.heat.wrapping_add(1);
        }
        let result = rt.run();
        rt.top = top;
        rt.realm = realm;
        result
    }

    /// Calls the function again and again: `next` gets the result of the last
    /// call, at first `None`, and gives the arguments of the next one, or `None`
    /// to stop.
    ///
    /// Without a compiler this stays in one run of the interpreter: a callback
    /// that returns starts the next call by itself. Entering and leaving the
    /// interpreter takes longer than most callbacks do.
    #[inline]
    pub fn each<const N: usize, F>(&self, rt: &mut Runtime, this: Value, next: F) -> Result<()>
    where
        F: FnMut(&mut Runtime, Option<Value>) -> Result<Option<[Value; N]>>,
    {
        let mut each = Each {
            repeat: Repeat {
                step: step::<N, F>,
                finished: false,
            },
            stays: self.code.is_some() && !rt.has_jit(),
            caller: *self,
            this,
            top: rt.top,
            realm: rt.realm,
            args: [Value::UNDEFINED; N],
            next,
        };
        let at = &raw mut each;
        let mut returned = Value::EMPTY;
        // SAFETY: `each` stays where it is until the last frame that refers to it
        // is gone, and is only used through `at`.
        unsafe {
            while step::<N, F>(rt, at.cast(), returned)? {
                returned = if (*at).stays {
                    let result = rt.run_loop::<false>();
                    (rt.top, rt.realm) = ((*at).top, (*at).realm);
                    let value = result?;
                    if (*at).repeat.finished {
                        break;
                    }
                    // A tail call has put another function in the place of the
                    // callback, which returned here.
                    value
                } else {
                    self.call(rt, this, (*at).args)?
                };
            }
        }
        Ok(())
    }
}

/// What a frame with `REPEAT` has in the place of its arguments.
pub(crate) struct Repeat {
    /// Takes what a call returned, its frame being gone, or `EMPTY` before the
    /// first one, and pushes the frame of the next. False if there is none.
    pub step: unsafe fn(&mut Runtime, *mut Repeat, Value) -> Result<bool>,
    /// It has said so.
    finished: bool,
}

/// The state of `Caller::each`.
#[repr(C)]
struct Each<const N: usize, F> {
    repeat: Repeat,
    /// Whether calls are frames that the interpreter goes on from by itself.
    /// Otherwise `step` leaves the arguments in `args`.
    stays: bool,
    caller: Caller,
    this: Value,
    top: *mut Value,
    realm: Realm,
    args: [Value; N],
    next: F,
}

/// # Safety
/// `repeat` is the start of an `Each` with these parameters.
unsafe fn step<const N: usize, F>(
    rt: &mut Runtime,
    repeat: *mut Repeat,
    value: Value,
) -> Result<bool>
where
    F: FnMut(&mut Runtime, Option<Value>) -> Result<Option<[Value; N]>>,
{
    let each = repeat as *mut Each<N, F>;
    // SAFETY: by the contract.
    unsafe {
        (rt.top, rt.realm) = ((*each).top, (*each).realm);
        rt.tick()?;
        // The only place that asks, so that all of it can be one function.
        let returned = (!value.is_empty()).then_some(value);
        if let Some(args) = ((*each).next)(rt, returned)? {
            if (*each).stays && value.is_empty() {
                // This may change everything about the code that `push` looks at.
                let code = (*each).caller.code.unwrap_unchecked();
                rt.ready_code(code)?;
                // Which may not have been known before. `call` sees to it.
                (*each).stays = !code.flags.needs_arguments;
            }
            if (*each).stays && !Each::push(each, rt, args) {
                if !value.is_empty() {
                    // There was room for the same frame before. Going on
                    // without one would run the frame below.
                    return rt.stack_overflow().and(Ok(false));
                }
                // The ordinary way says what is wrong.
                (*each).stays = false;
            }
            (*each).args = args;
            return Ok(true);
        }
        (*each).repeat.finished = true;
    }
    Ok(false)
}

impl<const N: usize, F> Each<N, F> {
    /// Pushes a frame of the callback, as `Caller::call` does. False if there is
    /// no room for one.
    ///
    /// # Safety
    /// `at` is good for as long as the frame is. The callback's code is ready and
    /// needs no arguments besides its parameters.
    #[inline(always)]
    unsafe fn push(at: *mut Each<N, F>, rt: &mut Runtime, args: [Value; N]) -> bool {
        // SAFETY: by the contract, and as in `Caller::call`.
        unsafe {
            let (f, this, top) = ((*at).caller.f, (*at).this, (*at).top);
            let mut code = (*at).caller.code.unwrap_unchecked();
            let base = top.add(LINKAGE);
            let new_top = base.add(code.register_count as usize);
            let frame = rt.frame.add(1);
            if new_top.add(N) >= rt.top_limit || frame >= rt.frames_end {
                return false;
            }
            top.write(f.into());
            top.add(1).write(this);
            (base as *mut [Value; N]).write(args);
            for i in N..code.param_count as usize {
                base.add(i).write(Value::UNDEFINED);
            }
            (&raw mut (*frame).code).write(Some(code));
            (*frame).base = base;
            (*frame).pc = code.instructions.as_ptr();
            (*frame).result = 0;
            (*frame).flags = frame_flag::ENTRY | frame_flag::REPEAT;
            (*frame).native_pc = std::ptr::null();
            (*frame).args = at as *const Value;
            (*rt.frame).native_pc = std::ptr::null();
            rt.frame = frame;
            rt.top = new_top;
            rt.realm = code.realm;
            code.heat = code.heat.wrapping_add(1);
        }
        true
    }
}
