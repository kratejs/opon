//! Rust closures as JavaScript functions.

use super::{FromParams, Function, ParamRequirement, Params};
use crate::class::{Trace, Tracer};
use crate::{Ctx, IntoJs, Result, Value, result::callback};
use core::any::TypeId;
use core::marker::PhantomData;
use core::ptr::NonNull;
use opon_vm::{
    self as vm,
    host::{HostHeader, HostVTable, host_of_callee},
};

/// A closure, boxed, as the engine knows it.
#[repr(C)]
pub(crate) struct HostClosure<F> {
    header: HostHeader,
    f: F,
}

/// A type that is not one of a class. The engine needs an id for each box.
struct NoClass;

impl<F> HostClosure<F> {
    const VTABLE: &'static HostVTable = &HostVTable {
        type_id: TypeId::of::<NoClass>,
        trace: None,
        drop: Self::drop_box,
        in_use: |_| false,
        exotic: None,
        size: size_of::<Self>(),
    };

    unsafe fn drop_box(this: NonNull<HostHeader>) {
        // SAFETY: made by `into_host`.
        drop(unsafe { Box::from_raw(this.cast::<Self>().as_ptr()) });
    }

    fn into_host(f: F, vtable: &'static HostVTable) -> NonNull<HostHeader> {
        let this = Box::new(HostClosure {
            header: HostHeader::new(vtable),
            f,
        });
        NonNull::from(Box::leak(this)).cast()
    }

    /// The closure of the function that is being called.
    #[inline(always)]
    fn of_callee<'a>(args: &'a vm::Args) -> Option<&'a F> {
        let host = host_of_callee(args)?.cast::<Self>();
        // SAFETY: only used by the native function made for this type. The
        // callee keeps the closure alive during the call.
        Some(unsafe { &host.as_ref().f })
    }
}

fn throw_gone(rt: &mut vm::Runtime) -> vm::Result {
    rt.throw_type("The function cannot be called: its runtime is ending")
}

fn call<'js, F>(rt: &mut vm::Runtime, args: &vm::Args) -> vm::Result
where
    F: Fn(Params<'_, 'js>) -> Result<Value<'js>> + 'js,
{
    let Some(f) = HostClosure::<F>::of_callee(args) else {
        return throw_gone(rt);
    };
    let result = callback(rt, |ctx| {
        Ok(f(Params::new(ctx.clone(), args))?.into_js_value())
    });
    vm::heap::keep_alive(args.callee);
    checked(rt, args, result)
}

/// The engine relies on constructors to return objects.
#[inline(always)]
pub(crate) fn checked(rt: &mut vm::Runtime, args: &vm::Args, result: vm::Result) -> vm::Result {
    match result {
        Ok(value) if args.is_construct() && !value.is_object() => {
            rt.throw_type("The constructor did not return an object")
        }
        _ => result,
    }
}

pub(crate) fn new_function<'js, F>(ctx: &Ctx<'js>, length: usize, f: F) -> Result<Function<'js>>
where
    F: Fn(Params<'_, 'js>) -> Result<Value<'js>> + 'js,
{
    let length = u32::try_from(length).unwrap_or(u32::MAX);
    let f = ctx.make(|rt| {
        let host = HostClosure::into_host(f, HostClosure::<F>::VTABLE);
        // SAFETY: just made, with a vtable for its type.
        unsafe { rt.new_host_function(None, rt.names.empty, length, call::<F>, host) }
    })?;
    Ok(Function::from_js_value(ctx.clone(), f))
}

/// A function that works on the engine directly.
pub(crate) fn new_raw_function<F>(rt: &mut vm::Runtime, name: &str, length: u32, f: F) -> vm::Object
where
    F: Fn(&mut vm::Runtime, &vm::Args) -> vm::Result + 'static,
{
    fn call<F: Fn(&mut vm::Runtime, &vm::Args) -> vm::Result>(
        rt: &mut vm::Runtime,
        args: &vm::Args,
    ) -> vm::Result {
        match HostClosure::<F>::of_callee(args) {
            Some(f) => f(rt, args),
            None => throw_gone(rt),
        }
    }
    let host = HostClosure::into_host(f, HostClosure::<F>::VTABLE);
    let name = rt.key(name);
    // SAFETY: just made, with a vtable for its type.
    unsafe { rt.new_host_function(None, name, length, call::<F>, host) }
}

// ---------------------------------------------------------------------------
// With data that can be traced

struct Traced<'js, T, P, F> {
    data: T,
    f: F,
    _marker: PhantomData<fn(P) -> &'js ()>,
}

impl<'js, T: Trace<'js>, P, F> Traced<'js, T, P, F> {
    const VTABLE: &'static HostVTable = &HostVTable {
        trace: Some(Self::trace),
        ..*HostClosure::<Self>::VTABLE
    };

    unsafe fn trace(this: NonNull<HostHeader>, tracer: &mut vm::host::Tracer) {
        // SAFETY: the vtable belongs to this type.
        let this = unsafe { this.cast::<HostClosure<Self>>().as_ref() };
        this.f.data.trace(Tracer::new(tracer));
    }
}

pub(super) fn new_traced<'js, T, P, F>(ctx: &Ctx<'js>, data: T, f: F) -> Result<Function<'js>>
where
    T: Trace<'js> + 'js,
    F: IntoTracedFunc<'js, T, P> + 'js,
{
    fn call<'js, T: 'js, P, F: IntoTracedFunc<'js, T, P>>(
        rt: &mut vm::Runtime,
        args: &vm::Args,
    ) -> vm::Result {
        let Some(this) = HostClosure::<Traced<'js, T, P, F>>::of_callee(args) else {
            return throw_gone(rt);
        };
        let result = callback(rt, |ctx| {
            let params = Params::new(ctx.clone(), args);
            params.check_params(F::param_requirements())?;
            Ok(this.f.call(&this.data, params)?.into_js_value())
        });
        vm::heap::keep_alive(args.callee);
        checked(rt, args, result)
    }
    let length = u32::try_from(F::param_requirements().min()).unwrap_or(u32::MAX);
    let traced = Traced::<'js, T, P, F> {
        data,
        f,
        _marker: PhantomData,
    };
    let f = ctx.make(|rt| {
        let host = HostClosure::into_host(traced, Traced::<'js, T, P, F>::VTABLE);
        // SAFETY: just made, with a vtable for its type.
        unsafe { rt.new_host_function(None, rt.names.empty, length, call::<T, P, F>, host) }
    })?;
    Ok(Function::from_js_value(ctx.clone(), f))
}

/// Closures for [`Function::new_traced`]: they take a reference to the data,
/// then what [`Function::new`] accepts.
pub trait IntoTracedFunc<'js, T, P> {
    /// Returns the requirements this function has for the set of arguments used to call this
    /// function.
    fn param_requirements() -> ParamRequirement;

    /// Call the function with the given parameters.
    fn call(&self, data: &T, params: Params<'_, 'js>) -> Result<Value<'js>>;
}

macro_rules! impl_traced {
    ($($t:ident),*) => {
        impl<'js, T, R, Fun $(,$t)*> IntoTracedFunc<'js, T, ($($t,)*)> for Fun
        where
            Fun: Fn(&T $(,$t)*) -> R + 'js,
            ($($t,)*): FromParams<'js> + 'js,
            R: IntoJs<'js> + 'js,
        {
            fn param_requirements() -> ParamRequirement {
                <($($t,)*)>::param_requirements()
            }

            #[allow(non_snake_case)]
            fn call(&self, data: &T, params: Params<'_, 'js>) -> Result<Value<'js>> {
                let ctx = params.ctx().clone();
                let ($($t,)*) = <($($t,)*)>::from_params(&mut params.access())?;
                self(data $(,$t)*).into_js(&ctx)
            }
        }
    };
}
impl_traced!();
impl_traced!(A);
impl_traced!(A, B);
impl_traced!(A, B, C);
impl_traced!(A, B, C, D);
impl_traced!(A, B, C, D, E);
impl_traced!(A, B, C, D, E, G);
impl_traced!(A, B, C, D, E, G, H);
