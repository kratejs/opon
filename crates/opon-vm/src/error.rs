//! Making and throwing errors.

use crate::cell::Kind;
use crate::code::Code;
use crate::function::Args;
use crate::heap::Marker;
use crate::object::{Data, Internal, NativeData, Object};
use crate::realm::Intrinsic;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::string::JsString;
use crate::symbol::PropertyKey;
use crate::value::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Error,
    Type,
    Range,
    Syntax,
    Reference,
    Eval,
    Uri,
    /// quickjs-ng's `InternalError`: out of memory and the like.
    Internal,
    Aggregate,
    Suppressed,
}

impl ErrorKind {
    pub fn name(self) -> &'static str {
        match self {
            ErrorKind::Error => "Error",
            ErrorKind::Type => "TypeError",
            ErrorKind::Range => "RangeError",
            ErrorKind::Syntax => "SyntaxError",
            ErrorKind::Reference => "ReferenceError",
            ErrorKind::Eval => "EvalError",
            ErrorKind::Uri => "URIError",
            ErrorKind::Internal => "InternalError",
            ErrorKind::Aggregate => "AggregateError",
            ErrorKind::Suppressed => "SuppressedError",
        }
    }
    pub(crate) fn constructor(self) -> Intrinsic {
        match self {
            ErrorKind::Error => Intrinsic::ErrorConstructor,
            ErrorKind::Type => Intrinsic::TypeErrorConstructor,
            ErrorKind::Range => Intrinsic::RangeErrorConstructor,
            ErrorKind::Syntax => Intrinsic::SyntaxErrorConstructor,
            ErrorKind::Reference => Intrinsic::ReferenceErrorConstructor,
            ErrorKind::Eval => Intrinsic::EvalErrorConstructor,
            ErrorKind::Uri => Intrinsic::UriErrorConstructor,
            ErrorKind::Internal => Intrinsic::InternalErrorConstructor,
            ErrorKind::Aggregate => Intrinsic::AggregateErrorConstructor,
            ErrorKind::Suppressed => Intrinsic::SuppressedErrorConstructor,
        }
    }
    pub fn prototype(self) -> Intrinsic {
        match self {
            ErrorKind::Error => Intrinsic::ErrorPrototype,
            ErrorKind::Type => Intrinsic::TypeErrorPrototype,
            ErrorKind::Range => Intrinsic::RangeErrorPrototype,
            ErrorKind::Syntax => Intrinsic::SyntaxErrorPrototype,
            ErrorKind::Reference => Intrinsic::ReferenceErrorPrototype,
            ErrorKind::Eval => Intrinsic::EvalErrorPrototype,
            ErrorKind::Uri => Intrinsic::UriErrorPrototype,
            ErrorKind::Internal => Intrinsic::InternalErrorPrototype,
            ErrorKind::Aggregate => Intrinsic::AggregateErrorPrototype,
            ErrorKind::Suppressed => Intrinsic::SuppressedErrorPrototype,
        }
    }
}

/// Marks an object as having `[[ErrorData]]`, and keeps the call stack.
///
/// Most errors are caught without a look at their stack, so its text is made
/// when `Error.prototype.stack` first asks for it.
#[derive(Default)]
pub struct ErrorData {
    /// Innermost first.
    pub frames: Vec<StackFrame>,
    /// `file:line:column` of a syntax error, which goes above the frames.
    pub position: Option<String>,
    /// The text once made; `None` before.
    pub text: Option<Value>,
    /// Instead of `frames`, for `Hooks::stack`.
    pub calls: Vec<CallInfo>,
    /// The innermost call, also after the text was made; with `Hooks::stack`.
    pub origin: Option<StackFrame>,
    /// Source, start and end of a syntax error.
    pub place: Option<(std::rc::Rc<crate::code::Source>, u32, u32)>,
}
/// One call in a stack.
#[derive(Clone, Copy)]
pub struct CallInfo {
    pub frame: StackFrame,
    pub function: Value,
    pub this: Value,
    pub is_constructor: bool,
}
/// Makes the value of `stack` for an object from the calls, innermost first,
/// that were running when it was made or given to `Error.captureStackTrace`.
///
/// With this hook, `stack` is an own accessor property as in V8, and the hook
/// runs when it is first read. `Error.prepareStackTrace` is the hook's affair.
pub type StackHook = fn(&mut Runtime, Object, &[CallInfo]) -> Result;

/// The stack of an object that is no error.
struct CapturedStack(ErrorData);
impl NativeData for CapturedStack {
    const KIND: Kind = Kind::Internal;
    fn trace(&self, marker: &mut Marker) {
        self.0.trace(marker);
    }
}
/// A running function and the instruction it is at.
#[derive(Clone, Copy)]
pub struct StackFrame {
    pub code: Internal<Code>,
    pub pc: u32,
    /// Not running, but awaiting what the frame before it will return.
    pub is_async: bool,
}
impl std::fmt::Display for StackFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (line, column) = self.code.position(self.pc as usize);
        let file = &self.code.unit.source.name;
        if self.is_async {
            f.write_str("async ")?;
        }
        match &*self.code.name_text() {
            "" => write!(f, "{file}:{line}:{column}"),
            name => write!(f, "{name} ({file}:{line}:{column})"),
        }
    }
}
impl NativeData for ErrorData {
    const KIND: Kind = Kind::Error;
    fn trace(&self, marker: &mut Marker) {
        self.frames
            .iter()
            .for_each(|f| marker.mark(f.code.as_cell()));
        for call in &self.calls {
            marker.mark(call.frame.code.as_cell());
            marker.values(&[call.function, call.this]);
        }
        self.origin
            .iter()
            .for_each(|f| marker.mark(f.code.as_cell()));
        marker.external += self.calls.capacity() * size_of::<CallInfo>();
        marker.value(self.text.unwrap_or(Value::EMPTY));
        marker.external += self.frames.capacity() * size_of::<StackFrame>();
    }
}

impl Runtime {
    /// An error object with the current call stack.
    pub fn new_error_object(&mut self, proto: Option<Object>) -> Object {
        if self.hooks.stack.is_some() {
            let error = self.new_native(proto, ErrorData::default());
            // It is new, so this cannot fail.
            let _ = self.capture_calls(error, None);
            return error;
        }
        let frames = self.stack_frames(None);
        self.note_external(frames.capacity() * size_of::<StackFrame>());
        // The vector hides the code from the collector, but not from this:
        // every function in it is still running.
        self.new_native(
            proto,
            ErrorData {
                frames,
                ..ErrorData::default()
            },
        )
    }

    /// Gives an object a `stack` for `Hooks::stack` to make when it is read.
    pub(crate) fn capture_calls(&mut self, o: Object, below: Option<Object>) -> Result<()> {
        let mut calls = Vec::new();
        self.walk_stack(below, |call| calls.push(call));
        self.note_external(calls.capacity() * size_of::<CallInfo>());
        // Everything in the list is running, or waits for something that is.
        let origin = calls.first().map(|call| call.frame);
        let stack = ErrorData {
            calls,
            origin,
            ..ErrorData::default()
        };
        let holder = match o.data::<ErrorData>() {
            Some(mut data) => {
                (data.calls, data.text) = (stack.calls, None);
                data.origin = data.origin.or(origin);
                Value::UNDEFINED
            }
            None => self.new_internal(CapturedStack(stack)).to_value(),
        };
        let mut realm = self.realm;
        let accessor = match realm.stack_accessor.filter(|_| holder.is_undefined()) {
            Some(accessor) => accessor,
            None => {
                let data = [holder, Value::UNDEFINED];
                let get = self.new_native_closure(read_stack, 0, data);
                let set = self.new_native_closure(write_stack, 1, data);
                let accessor = self.new_accessor(get.into(), set.into());
                if holder.is_undefined() {
                    realm.stack_accessor = Some(accessor);
                }
                accessor
            }
        };
        let key = self.names.stack;
        if o.shape(self).lookup(key).is_none()
            && !o.has_flag(crate::cell::flag::NON_EXTENSIBLE | crate::cell::flag::EXOTIC)
        {
            self.add_slot(
                o,
                key,
                accessor.to_slot(),
                attr::ACCESSOR | attr::CONFIGURABLE,
            );
            return Ok(());
        }
        let descriptor = crate::props::Descriptor {
            get: Some(accessor.get()),
            set: Some(accessor.set()),
            enumerable: Some(false),
            configurable: Some(true),
            ..Default::default()
        };
        self.define_or_throw(o, key, &descriptor)
    }

    /// The value of the stack in `data`, which belongs to `o`.
    fn made_stack(&mut self, o: Object, mut data: Data<ErrorData>) -> Result {
        if let Some(text) = data.text {
            return Ok(text);
        }
        let Some(hook) = self.hooks.stack else {
            return Ok(Value::UNDEFINED);
        };
        // They stay where the collector sees them until this is done, and code
        // that asks again meanwhile gets nothing.
        let calls = data.calls.clone();
        data.text = Some(Value::UNDEFINED);
        let result = hook(self, o, &calls);
        match result {
            Ok(text) => {
                data.text = Some(text);
                data.calls = Vec::new();
            }
            Err(_) => data.text = None,
        }
        result
    }

    pub fn new_error(&mut self, kind: ErrorKind, message: &str) -> Object {
        let proto = self.intrinsic(kind.prototype());
        let error = self.new_error_object(Some(proto));
        let message = self.new_string(message);
        self.add_slot(error, self.names.message, message.into(), attr::HIDDEN);
        if self.prepare_error(error).is_err() {
            // Termination, which the next check finds again.
            self.fuel = 0;
        }
        error
    }

    /// A property found without running user code.
    fn peek(&self, o: Object, key: PropertyKey) -> Option<JsString> {
        let mut next = Some(o);
        while let Some(o) = next {
            if let Some(p) = self.ordinary_own_property(o, key) {
                return if p.accessor().is_none() {
                    p.value.as_string()
                } else {
                    None
                };
            }
            next = o.shape(self).proto();
        }
        None
    }

    /// What V8 puts in `stack`: the error as a string, then the calls.
    pub fn stack_text(&self, o: Object, position: Option<&str>, frames: &[StackFrame]) -> String {
        use std::fmt::Write;
        let name = self
            .peek(o, self.names.name)
            .map_or("Error".into(), |s| s.to_rust_string());
        let message = self.peek(o, self.names.message).map(|s| s.to_rust_string());
        let mut out = name;
        if let Some(message) = message.filter(|m| !m.is_empty()) {
            if !out.is_empty() {
                out.push_str(": ");
            }
            out.push_str(&message);
        }
        if let Some(position) = position {
            let _ = write!(out, "\n    at {position}");
        }
        for frame in frames {
            let _ = write!(out, "\n    at {frame}");
        }
        out
    }

    /// The text of an error's stack; undefined for other objects.
    pub fn error_stack(&mut self, o: Object) -> Value {
        let Some(mut data) = o.data::<ErrorData>() else {
            return Value::UNDEFINED;
        };
        if let Some(text) = data.text {
            return text;
        }
        if self.hooks.stack.is_some() {
            let made = self.made_stack(o, data);
            return match self.catch(made) {
                Ok(Ok(text)) => text,
                _ => Value::UNDEFINED,
            };
        }
        let text = self.stack_text(o, data.position.as_deref(), &data.frames);
        let text = self.string_value(&text);
        data.text = Some(text);
        data.frames = Vec::new();
        text
    }

    #[cold]
    pub fn throw_error<T>(&mut self, kind: ErrorKind, message: &str) -> Result<T> {
        let error = self.new_error(kind, message);
        self.throw(error.into())
    }
    #[cold]
    pub fn throw_type<T>(&mut self, message: &str) -> Result<T> {
        self.throw_error(ErrorKind::Type, message)
    }
    #[cold]
    pub fn throw_range<T>(&mut self, message: &str) -> Result<T> {
        self.throw_error(ErrorKind::Range, message)
    }
    #[cold]
    pub fn throw_reference<T>(&mut self, message: &str) -> Result<T> {
        self.throw_error(ErrorKind::Reference, message)
    }
    #[cold]
    pub fn throw_syntax<T>(&mut self, message: &str) -> Result<T> {
        self.throw_error(ErrorKind::Syntax, message)
    }

    /// A value for an error message: short, and without running user code.
    pub fn describe(&mut self, value: Value) -> String {
        if let Some(s) = value.as_string() {
            let mut text = s.to_rust_string();
            if text.chars().count() > 40 {
                text = text.chars().take(40).chain("...".chars()).collect();
            }
            return format!("{text:?}");
        }
        if let Some(symbol) = value.as_symbol() {
            return crate::symbol::PropertyKey::symbol(symbol).display();
        }
        match value.as_object() {
            Some(o) if o.is_callable() => "function".into(),
            Some(o) if o.is_array_kind() => "[object Array]".into(),
            Some(_) => "#<Object>".into(),
            None => match self.to_string(value) {
                Ok(s) => s.to_rust_string(),
                Err(_) => {
                    self.take_exception();
                    "value".into()
                }
            },
        }
    }
}

/// The data that the accessor `stack` is about, and the object it belongs to:
/// in the function, or in the error that is `this` or a prototype of it.
fn stack_data(rt: &Runtime, args: &Args) -> Option<(Object, Data<ErrorData>)> {
    let this = args.this.as_object()?;
    if let Some(captured) = Internal::<CapturedStack>::from_value(args.data(0)) {
        // SAFETY: a field of live data, which the function keeps alive.
        let data = unsafe { Data::from_ptr(&raw mut (*captured.data().as_ptr()).0) };
        return Some((this, data));
    }
    let mut next = Some(this);
    while let Some(o) = next {
        if let Some(data) = o.data::<ErrorData>() {
            return Some((o, data));
        }
        next = o.shape(rt).proto();
    }
    None
}
fn read_stack(rt: &mut Runtime, args: &Args) -> Result {
    match stack_data(rt, args) {
        Some((o, data)) => rt.made_stack(o, data),
        None => Ok(Value::UNDEFINED),
    }
}
fn write_stack(rt: &mut Runtime, args: &Args) -> Result {
    if let Some((_, mut data)) = stack_data(rt, args) {
        data.text = Some(args.get(0));
        data.calls = Vec::new();
    }
    Ok(Value::UNDEFINED)
}
