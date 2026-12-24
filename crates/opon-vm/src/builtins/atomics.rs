//! `Atomics`. The waiter lists are in `crate::waiters`.

use super::array_buffer::throw_immutable;
use super::typed_array::{element_of, throw_out_of_bounds};
use crate::elem::Elem;
use crate::function::Args;
use crate::object::Object;
use crate::runtime::{Result, Runtime};
use crate::shape::attr;
use crate::typed_array::{Element, SharedBufferData, element_ptr, is_immutable, length, view};
use crate::value::Value;
use crate::waiters::{self, Outcome, Place};
use std::sync::atomic::*;
use std::time::Duration;

pub(crate) fn init(rt: &mut Runtime) {
    let atomics = rt.new_object();
    rt.expect_properties(atomics, 15);
    rt.realm.set(crate::realm::Intrinsic::Atomics, atomics);
    for (name, op) in [
        ("add", ADD),
        ("and", AND),
        ("exchange", EXCHANGE),
        ("or", OR),
        ("sub", SUB),
        ("xor", XOR),
    ] {
        rt.define_method_fn(atomics, name, 3, read_modify_write, op);
    }
    rt.define_methods(
        atomics,
        &[
            ("compareExchange", 4, compare_exchange),
            ("isLockFree", 1, is_lock_free),
            ("load", 2, load),
            ("notify", 3, notify),
            ("pause", 0, pause),
            ("store", 3, store),
            ("wait", 4, wait),
            ("waitAsync", 4, wait_async),
        ],
    );
    rt.define_tag(atomics, "Atomics");
}

const ADD: i32 = 0;
const AND: i32 = 1;
const EXCHANGE: i32 = 2;
const OR: i32 = 3;
const SUB: i32 = 4;
const XOR: i32 = 5;

/// `ValidateIntegerTypedArray` and `ValidateAtomicAccess`: the array and the
/// index of an element it has.
fn validate(
    rt: &mut Runtime,
    args: &Args,
    waitable: bool,
    writes: bool,
) -> Result<(Object, usize)> {
    let o = validate_array(rt, args.get(0), waitable, writes)?;
    let length = length(o).expect("validated");
    let i = validate_index(rt, args.get(1), length)?;
    Ok((o, i))
}

fn validate_array(rt: &mut Runtime, value: Value, waitable: bool, writes: bool) -> Result<Object> {
    let Some(o) = value.as_object().filter(|&o| view(o).is_some()) else {
        return rt.throw_type("[object Object] is not an integer typed array.");
    };
    let view = view(o).expect("checked");
    let element = view.element;
    if writes && is_immutable(view.buffer) {
        return throw_immutable(rt, "Atomics operation");
    }
    if view.current_length().is_none() {
        return throw_out_of_bounds(rt, o, "Atomics operation");
    }
    let fits = match element {
        Element::Int32 | Element::BigInt64 => true,
        Element::Uint8Clamped | Element::Float16 | Element::Float32 | Element::Float64 => false,
        _ => !waitable,
    };
    if !fits {
        let wanted = if waitable {
            "an int32 or BigInt64"
        } else {
            "an integer"
        };
        return rt.throw_type(&format!("[object Array] is not {wanted} typed array."));
    }
    Ok(o)
}

fn validate_index(rt: &mut Runtime, value: Value, length: usize) -> Result<usize> {
    let i = rt.to_index(value)?;
    if i >= length as u64 {
        return rt.throw_range("Invalid atomic access index");
    }
    Ok(i as usize)
}

/// `RevalidateAtomicAccess`: the element's address, now that user code ran.
fn revalidate(rt: &mut Runtime, o: Object, i: usize) -> Result<*mut u8> {
    if let Some((ptr, _)) = element_ptr(o, i) {
        return Ok(ptr);
    }
    if length(o).is_none() {
        return throw_out_of_bounds(rt, o, "Atomics operation");
    }
    rt.throw_range("Invalid atomic access index")
}

/// Converts an operand: a BigInt, or an integer as a number.
fn operand(rt: &mut Runtime, element: Element, value: Value) -> Result {
    if element.is_bigint() {
        rt.to_bigint(value)
    } else {
        Ok(rt.to_integer(value)?.into())
    }
}

/// Runs `$body` with the atomic type `$A` and the plain type `$T` of an
/// integer element.
macro_rules! with_atomic {
    ($element:expr, $T:ident, $A:ident => $body:expr) => {
        match $element {
            Element::Int8 => {
                type $T = i8;
                type $A = AtomicI8;
                $body
            }
            Element::Uint8 => {
                type $T = u8;
                type $A = AtomicU8;
                $body
            }
            Element::Int16 => {
                type $T = i16;
                type $A = AtomicI16;
                $body
            }
            Element::Uint16 => {
                type $T = u16;
                type $A = AtomicU16;
                $body
            }
            Element::Int32 => {
                type $T = i32;
                type $A = AtomicI32;
                $body
            }
            Element::Uint32 => {
                type $T = u32;
                type $A = AtomicU32;
                $body
            }
            Element::BigInt64 => {
                type $T = i64;
                type $A = AtomicI64;
                $body
            }
            Element::BigUint64 => {
                type $T = u64;
                type $A = AtomicU64;
                $body
            }
            _ => unreachable!("`validate_array` lets integers through"),
        }
    };
}

fn read_modify_write(rt: &mut Runtime, args: &Args) -> Result {
    let (o, i) = validate(rt, args, false, true)?;
    let element = element_of(o);
    let value = operand(rt, element, args.get(2))?;
    let ptr = revalidate(rt, o, i)?;
    with_atomic!(element, T, A => {
        let value = T::from_value(value);
        // SAFETY: an element of a live buffer; elements are aligned.
        let cell = unsafe { &*(ptr as *const A) };
        let old = match args.magic() {
            ADD => cell.fetch_add(value, Ordering::SeqCst),
            AND => cell.fetch_and(value, Ordering::SeqCst),
            EXCHANGE => cell.swap(value, Ordering::SeqCst),
            OR => cell.fetch_or(value, Ordering::SeqCst),
            SUB => cell.fetch_sub(value, Ordering::SeqCst),
            _ => cell.fetch_xor(value, Ordering::SeqCst),
        };
        Ok(old.to_value(rt))
    })
}

fn compare_exchange(rt: &mut Runtime, args: &Args) -> Result {
    let (o, i) = validate(rt, args, false, true)?;
    let element = element_of(o);
    let expected = operand(rt, element, args.get(2))?;
    let replacement = operand(rt, element, args.get(3))?;
    let ptr = revalidate(rt, o, i)?;
    with_atomic!(element, T, A => {
        // SAFETY: as in `read_modify_write`.
        let cell = unsafe { &*(ptr as *const A) };
        let (expected, new) = (T::from_value(expected), T::from_value(replacement));
        let (Ok(old) | Err(old)) =
            cell.compare_exchange(expected, new, Ordering::SeqCst, Ordering::SeqCst);
        Ok(old.to_value(rt))
    })
}

fn load(rt: &mut Runtime, args: &Args) -> Result {
    let (o, i) = validate(rt, args, false, false)?;
    let ptr = revalidate(rt, o, i)?;
    with_atomic!(element_of(o), T, A => {
        // SAFETY: as in `read_modify_write`.
        let value: T = unsafe { &*(ptr as *const A) }.load(Ordering::SeqCst);
        Ok(value.to_value(rt))
    })
}

fn store(rt: &mut Runtime, args: &Args) -> Result {
    let (o, i) = validate(rt, args, false, true)?;
    let element = element_of(o);
    let value = operand(rt, element, args.get(2))?;
    let ptr = revalidate(rt, o, i)?;
    with_atomic!(element, T, A => {
        // SAFETY: as in `read_modify_write`.
        unsafe { &*(ptr as *const A) }.store(T::from_value(value), Ordering::SeqCst)
    });
    Ok(value)
}

fn is_lock_free(rt: &mut Runtime, args: &Args) -> Result {
    let n = rt.to_integer(args.get(0))?;
    Ok([1.0, 2.0, 4.0, 8.0].contains(&n).into())
}

fn pause(rt: &mut Runtime, args: &Args) -> Result {
    let n = args.get(0);
    if !n.is_undefined()
        && !(n.is_number() && n.as_number().is_finite() && n.as_number().fract() == 0.0)
    {
        return rt.throw_type("Atomics.pause: the argument must be an integral number");
    }
    let rounds = if n.is_undefined() {
        1.0
    } else {
        n.as_number().clamp(1.0, 64.0)
    };
    for _ in 0..rounds as u32 {
        std::hint::spin_loop();
    }
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Waiting

fn notify(rt: &mut Runtime, args: &Args) -> Result {
    let (o, i) = validate(rt, args, true, false)?;
    let count = match args.get(2) {
        Value::UNDEFINED => usize::MAX,
        // The cast saturates.
        count => rt.to_integer(count)?.max(0.0) as usize,
    };
    let view = view(o).expect("validated");
    if view.buffer.data::<SharedBufferData>().is_none() {
        return Ok(Value::ZERO);
    }
    // Shared buffers do not shrink, so the element is still there.
    let address = view.ptr as usize + i * view.element.size();
    Ok(waiters::notify(rt, address, count)?.into())
}

/// The first half of `DoWait`: where to wait, what for, and how long.
struct Wait {
    place: Place,
    element: Element,
    expected: i64,
    timeout: Option<Duration>,
}
impl Wait {
    fn new(rt: &mut Runtime, args: &Args) -> Result<Wait> {
        let o = validate_array(rt, args.get(0), true, false)?;
        let Some(data) = view(o)
            .expect("validated")
            .buffer
            .data::<SharedBufferData>()
        else {
            return rt.throw_type("[object Int32Array] is not a shared typed array.");
        };
        let storage = data.storage.clone();
        let i = validate_index(rt, args.get(1), length(o).expect("shared"))?;
        let element = element_of(o);
        let expected = if element.is_bigint() {
            i64::from_value(rt.to_bigint(args.get(2))?)
        } else {
            rt.to_int32(args.get(2))? as i64
        };
        let timeout = rt.to_number(args.get(3))?;
        let timeout = if timeout.is_nan() {
            f64::INFINITY
        } else {
            timeout.max(0.0)
        };
        // What does not fit is as good as for ever.
        let timeout = Duration::try_from_secs_f64(timeout / 1000.0).ok();
        let address = view(o).expect("validated").ptr as usize + i * element.size();
        Ok(Wait {
            place: Place { storage, address },
            element,
            expected,
            timeout,
        })
    }

    /// Compares the memory with the expected value.
    fn check(&self) -> impl Fn() -> bool + use<> {
        let (address, element, expected) = (self.place.address, self.element, self.expected);
        move || {
            // SAFETY: an aligned element of storage that the waiter holds.
            unsafe {
                if element.is_bigint() {
                    (*(address as *const AtomicI64)).load(Ordering::SeqCst) == expected
                } else {
                    (*(address as *const AtomicI32)).load(Ordering::SeqCst) as i64 == expected
                }
            }
        }
    }
}

fn wait(rt: &mut Runtime, args: &Args) -> Result {
    let wait = Wait::new(rt, args)?;
    if !rt.events.can_block {
        return rt.throw_type("Atomics.wait cannot be called in this context");
    }
    let check = wait.check();
    let outcome = waiters::wait(rt, wait.place, check, wait.timeout)?;
    Ok(outcome_name(rt, outcome))
}

fn outcome_name(rt: &mut Runtime, outcome: Outcome) -> Value {
    rt.string_value(match outcome {
        Outcome::Ok => "ok",
        Outcome::NotEqual => "not-equal",
        Outcome::TimedOut => "timed-out",
    })
}

fn wait_async(rt: &mut Runtime, args: &Args) -> Result {
    let wait = Wait::new(rt, args)?;
    let promise = rt.new_promise();
    let check = wait.check();
    let outcome = waiters::wait_async(rt, wait.place, check, wait.timeout, promise);
    let is_async = outcome == Outcome::Ok;
    let value = if is_async {
        promise.into()
    } else {
        outcome_name(rt, outcome)
    };
    let result = rt.new_object();
    let key = rt.names.async_;
    rt.put_own(result, key, is_async.into(), attr::ALL);
    let key = rt.names.value;
    rt.put_own(result, key, value, attr::ALL);
    Ok(result.into())
}
