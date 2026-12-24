//! Jobs: computations that run at once, or on another thread with a callback
//! or a promise at the end.
//!
//! The constructor of a job class reads its arguments, copies what it needs and
//! makes a closure that knows nothing of the engine. `run()` runs it.

use super::errors::{operation_error, to_value};
use crate::bindings::bytes;
use crate::support::throw_plain;
use crate::wrap::{self, Parent, WrapState};
use opon_node_crypto::error::CryptoError;
use opon_vm::function::NativeFn;
use opon_vm::heap::Marker;
use opon_vm::{Args, Object, Result, Runtime, Value};
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Calls `ondone(error, result)`.
    Async,
    /// `run()` returns `[error, result]`.
    Sync,
    /// `run()` returns a promise.
    Web,
}
impl Mode {
    pub fn of(args: &Args) -> Mode {
        match crate::support::int_arg(args, 0) {
            0 => Mode::Async,
            2 => Mode::Web,
            _ => Mode::Sync,
        }
    }
}

/// Makes the result out of something computed. `held` is the value that the
/// constructor wanted kept.
type Make = Box<dyn FnOnce(&mut Runtime, Mode, Value) -> Result + Send>;

pub enum Output {
    Bool(bool),
    /// An `ArrayBuffer`.
    Bytes(Zeroizing<Vec<u8>>),
    /// A `Buffer`, or for WebCrypto an `ArrayBuffer`.
    Buffer(Zeroizing<Vec<u8>>),
    Make(Make),
}
impl Output {
    pub fn bytes(bytes: Vec<u8>) -> Output {
        Output::Bytes(Zeroizing::new(bytes))
    }
    pub fn buffer(bytes: Vec<u8>) -> Output {
        Output::Buffer(Zeroizing::new(bytes))
    }
    pub fn make(f: impl FnOnce(&mut Runtime, Mode, Value) -> Result + Send + 'static) -> Output {
        Output::Make(Box::new(f))
    }
    fn into_value(self, rt: &mut Runtime, mode: Mode, held: Value) -> Result {
        match self {
            Output::Bool(value) => Ok(value.into()),
            Output::Bytes(b) => bytes::array_buffer(rt, &b),
            Output::Buffer(b) if mode == Mode::Web => bytes::array_buffer(rt, &b),
            Output::Buffer(b) => bytes::buffer(rt, &b),
            Output::Make(make) => make(rt, mode, held),
        }
    }
}
pub type Answer = std::result::Result<Output, CryptoError>;
type Work = Box<dyn FnOnce() -> Answer + Send>;

struct Job {
    mode: Mode,
    work: Option<Work>,
    held: Value,
}
impl WrapState for Job {
    fn trace(&self, marker: &mut Marker) {
        marker.value(self.held);
    }
}

/// Makes the job in its constructor.
pub fn construct(
    rt: &mut Runtime,
    args: &Args,
    provider: &'static str,
    held: Value,
    work: impl FnOnce() -> Answer + Send + 'static,
) -> Result {
    if !args.is_construct() {
        return crate::support::illegal(rt);
    }
    let mode = Mode::of(args);
    wrap::construct_request(
        rt,
        args,
        provider,
        Job {
            mode,
            work: Some(Box::new(work)),
            held,
        },
    )
}

pub fn define(rt: &mut Runtime, target: Object, list: &[(&str, NativeFn)]) {
    for &(name, construct) in list {
        wrap::define_class(rt, target, name, Parent::Async, construct, &[("run", run)]);
    }
}

fn run(rt: &mut Runtime, args: &Args) -> Result {
    let job = wrap::state::<Job>(rt, args.this)?;
    let object = args.this.as_object().expect("it has a state");
    let Some(work) = job.work.take() else {
        return throw_plain(rt, "The job has run already");
    };
    match job.mode {
        Mode::Sync => {
            let answer = work();
            let [error, result] = settle(rt, answer, Mode::Sync, job.held)?;
            Ok(rt.new_array_from(&[error, result]).into())
        }
        Mode::Async => {
            crate::pool::queue_work(rt, object.into(), work, |rt, object, answer| {
                let object = object.as_object().expect("a job");
                let held = wrap::state_of::<Job>(object).expect("a job").held;
                match settle(rt, answer, Mode::Async, held) {
                    Ok(values) => {
                        let list = opon_vm::List::from_slice(rt, &values);
                        wrap::call(rt, object, "ondone", &list);
                    }
                    Err(_) => crate::errors::report_uncaught(rt),
                }
                if let Some(wrap) = wrap::data(object) {
                    crate::async_hooks::emit_destroy(rt, wrap.ids.id);
                }
                Ok(())
            });
            Ok(Value::UNDEFINED)
        }
        Mode::Web => {
            let promise = rt.new_promise();
            let both = rt.new_array_from(&[object.into(), promise.into()]);
            crate::pool::queue_work(rt, both.into(), work, |rt, both, answer| {
                let both = both.as_object().expect("made above");
                let object = both.elements()[0].as_object().expect("a job");
                let promise = both.elements()[1].as_object().expect("a promise");
                let held = wrap::state_of::<Job>(object).expect("a job").held;
                let ids = wrap::data(object).expect("a job").ids;
                let scope = crate::async_hooks::in_scope(rt, object.into(), ids, |rt| {
                    let [error, result] = settle(rt, answer, Mode::Web, held)?;
                    if error.is_undefined() {
                        // Not `resolve_promise`: it would look for a `then`,
                        // which a program may have put on a prototype to get at
                        // keys that are not for it.
                        rt.fulfill_promise(promise, result);
                    } else {
                        let error = operation_error(rt, error);
                        rt.reject_promise(promise, error);
                    }
                    Ok(Value::UNDEFINED)
                });
                crate::errors::report_if_failed(rt, scope);
                crate::async_hooks::emit_destroy(rt, ids.id);
                Ok(())
            });
            Ok(promise.into())
        }
    }
}

/// `[error, result]`, one of which is `undefined`. An exception while the
/// result is made, such as from a wrong encoding, is an error too.
fn settle(rt: &mut Runtime, answer: Answer, mode: Mode, held: Value) -> Result<[Value; 2]> {
    let made = match answer {
        Ok(output) => {
            let made = output.into_value(rt, mode, held);
            rt.catch(made)?
        }
        Err(error) => Err(to_value(rt, &error)),
    };
    Ok(match made {
        Ok(value) => [Value::UNDEFINED, value],
        Err(error) => [error, Value::UNDEFINED],
    })
}

/// An array out of what a closure of `Output::make` has made.
pub fn pair(rt: &mut Runtime, first: Value, second: Value) -> Value {
    let list = rt.new_array_from(&[first, second]);
    list.into()
}
