//! `Error.prepareStackTrace` and the call sites it is given.
//!
//! As in quickjs-ng, the function is called when the stack is captured, not
//! when somebody asks for it. Calls of built-in functions are not among the
//! call sites, as they are not in stack traces either.

use crate::cell::Kind;
use crate::error::{ErrorData, StackFrame};
use crate::function::{Args, NativeFn, is_callable};
use crate::heap::Marker;
use crate::object::{List, NativeData, Object};
use crate::runtime::{Result, Runtime};
use crate::value::Value;

struct CallSite {
    frame: StackFrame,
    /// Undefined where the code is that of a whole script or module.
    function: Value,
    is_constructor: bool,
}
impl NativeData for CallSite {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.mark(self.frame.code.as_cell());
        marker.value(self.function);
    }
}

pub(crate) fn init(rt: &mut Runtime, error: Object) {
    let key = rt.key("prepareStackTrace");
    let get: NativeFn = |rt, _| Ok(rt.realm.prepare_stack_trace);
    let set: NativeFn = |rt, args| {
        rt.realm.prepare_stack_trace = args.get(0);
        Ok(Value::UNDEFINED)
    };
    rt.define_accessor(error, key, Some(get), Some(set), 0);
}

fn new_prototype(rt: &mut Runtime) -> Object {
    let proto = rt.new_object();
    let nothing: NativeFn = |_, _| Ok(Value::UNDEFINED);
    let null: NativeFn = |_, _| Ok(Value::NULL);
    let no: NativeFn = |_, _| Ok(false.into());
    rt.define_methods(
        proto,
        &[
            ("getColumnNumber", 0, |rt, args| {
                Ok((position(rt, args)?.1 as i32).into())
            }),
            ("getEnclosingColumnNumber", 0, |rt, args| {
                Ok((enclosing(rt, args)?.1 as i32).into())
            }),
            ("getEnclosingLineNumber", 0, |rt, args| {
                Ok((enclosing(rt, args)?.0 as i32).into())
            }),
            ("getEvalOrigin", 0, nothing),
            ("getFileName", 0, file_name),
            ("getFunction", 0, |rt, args| Ok(this(rt, args)?.function)),
            ("getFunctionName", 0, function_name),
            ("getLineNumber", 0, |rt, args| {
                Ok((position(rt, args)?.0 as i32).into())
            }),
            ("getMethodName", 0, null),
            ("getPromiseIndex", 0, null),
            ("getScriptNameOrSourceURL", 0, file_name),
            ("getThis", 0, nothing),
            ("getTypeName", 0, null),
            ("isAsync", 0, |rt, args| {
                Ok(this(rt, args)?.frame.is_async.into())
            }),
            ("isConstructor", 0, |rt, args| {
                Ok(this(rt, args)?.is_constructor.into())
            }),
            ("isEval", 0, |rt, args| {
                Ok(this(rt, args)?.frame.code.unit.unit.is_eval.into())
            }),
            ("isNative", 0, no),
            ("isPromiseAll", 0, no),
            ("isToplevel", 0, |rt, args| {
                Ok(this(rt, args)?.function.is_undefined().into())
            }),
            ("toString", 0, |rt, args| {
                let frame = this(rt, args)?.frame;
                let text = frame.to_string();
                Ok(rt.string_value(&text))
            }),
        ],
    );
    rt.define_tag(proto, "CallSite");
    proto
}

fn this(rt: &mut Runtime, args: &Args) -> Result<crate::object::Data<CallSite>> {
    match args.this.as_object().and_then(|o| o.data::<CallSite>()) {
        Some(data) => Ok(data),
        None => rt.throw_type("CallSite method called on an incompatible receiver"),
    }
}

fn position(rt: &mut Runtime, args: &Args) -> Result<(u32, u32)> {
    let frame = this(rt, args)?.frame;
    Ok(frame.code.position(frame.pc as usize))
}
fn enclosing(rt: &mut Runtime, args: &Args) -> Result<(u32, u32)> {
    let code = this(rt, args)?.frame.code;
    Ok(code.unit.source.position(code.source_range().0))
}
fn file_name(rt: &mut Runtime, args: &Args) -> Result {
    let code = this(rt, args)?.frame.code;
    Ok(rt.string_value(&code.unit.source.name))
}
fn function_name(rt: &mut Runtime, args: &Args) -> Result {
    let code = this(rt, args)?.frame.code;
    let name = rt.code_name(code);
    Ok(if name.is_empty() {
        Value::NULL
    } else {
        name.into()
    })
}

impl Runtime {
    /// Lets `Error.prepareStackTrace`, if it is a function, make the stack of
    /// `error`. `None` if there is no such function.
    pub(crate) fn prepared_stack(
        &mut self,
        error: Object,
        below: Option<Object>,
    ) -> Result<Option<Value>> {
        let prepare = self.realm.prepare_stack_trace;
        // Not with hardly any stack left: the function could only fail.
        if !is_callable(prepare) || self.has_little_stack() {
            return Ok(None);
        }
        let mut sites = List::new(self);
        let mut frames = List::new(self);
        let mut infos = Vec::new();
        self.walk_stack(below, |call| {
            infos.push((call.frame, call.function, call.is_constructor));
        });
        // The functions run, and so live; what awaits is held by its promise.
        // But making objects below must not depend on that.
        for &(_, function, _) in &infos {
            frames.push(self, function);
        }
        let proto = new_prototype(self);
        for (i, (frame, _, is_constructor)) in infos.into_iter().enumerate() {
            let function = if frame.code.is_top_level() {
                Value::UNDEFINED
            } else {
                frames[i]
            };
            let site = self.new_native(
                Some(proto),
                CallSite {
                    frame,
                    function,
                    is_constructor,
                },
            );
            sites.push(self, site.into());
        }
        let sites = sites.into_array(self);
        // Errors that it makes itself have ordinary stacks.
        let realm = self.realm;
        self.realm.prepare_stack_trace = Value::UNDEFINED;
        let constructor = self.intrinsic(crate::realm::Intrinsic::ErrorPrototype);
        let constructor = self.get(constructor, self.names.constructor)?;
        let result = self.call(prepare, constructor, &[error.into(), sites.into()]);
        let mut realm = realm;
        if realm.prepare_stack_trace.is_undefined() {
            realm.prepare_stack_trace = prepare;
        }
        // An exception takes the place of the stack, as in quickjs-ng.
        self.catch(result)
            .map(|r| Some(r.unwrap_or_else(|error| error)))
    }

    /// Gives a new error the stack that `Error.prepareStackTrace` makes.
    #[inline]
    pub(crate) fn prepare_error(&mut self, error: Object) -> Result<()> {
        if self.realm.prepare_stack_trace.is_undefined() {
            return Ok(());
        }
        if let Some(stack) = self.prepared_stack(error, None)?
            && let Some(mut data) = error.data::<ErrorData>()
        {
            data.text = Some(stack);
            data.frames = Vec::new();
        }
        Ok(())
    }
}
