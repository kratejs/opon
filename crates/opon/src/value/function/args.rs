use crate::{
    Ctx, FromJs, Function, IntoJs, Result, Value,
    function::{Flat, Opt, Rest, This},
};
use alloc::vec::Vec;

use super::Constructor;
use opon_vm::{self as vm, promise::Job};

const ARGS_ON_STACK: usize = 4;

enum ArgsSlice<'js> {
    Stack([Option<Value<'js>>; ARGS_ON_STACK], usize),
    Heap(Vec<Value<'js>>),
}

/// Struct for collecting arguments to a function call.
pub struct Args<'js> {
    ctx: Ctx<'js>,
    /// `None` for undefined, which is the usual case.
    this: Option<Value<'js>>,
    args: ArgsSlice<'js>,
}

impl<'js> Args<'js> {
    /// Returns a new args with space for a give number of arguments
    pub fn new(ctx: Ctx<'js>, args: usize) -> Args<'js> {
        Args {
            this: None,
            ctx,
            args: if args <= ARGS_ON_STACK {
                ArgsSlice::Stack([const { None }; ARGS_ON_STACK], 0)
            } else {
                ArgsSlice::Heap(Vec::with_capacity(args))
            },
        }
    }

    /// Returns a new args with space for any number of arguments
    pub fn new_unsized(ctx: Ctx<'js>) -> Args<'js> {
        Args {
            this: None,
            ctx,
            args: ArgsSlice::Heap(Vec::new()),
        }
    }

    /// Returns the context associated with these arguments.
    pub fn ctx(&self) -> &Ctx<'js> {
        &self.ctx
    }

    /// Add an argument to the list.
    pub fn push_arg<T: IntoJs<'js>>(&mut self, arg: T) -> Result<()> {
        let value = arg.into_js(&self.ctx)?;
        match &mut self.args {
            ArgsSlice::Stack(slots, len) if *len < ARGS_ON_STACK => {
                slots[*len] = Some(value);
                *len += 1;
            }
            ArgsSlice::Stack(slots, _) => {
                let mut heap: Vec<_> = slots.iter_mut().filter_map(Option::take).collect();
                heap.push(value);
                self.args = ArgsSlice::Heap(heap);
            }
            ArgsSlice::Heap(list) => list.push(value),
        }
        Ok(())
    }

    /// Add multiple arguments to the list.
    pub fn push_args<T, I>(&mut self, iter: I) -> Result<()>
    where
        T: IntoJs<'js>,
        I: IntoIterator<Item = T>,
    {
        for a in iter.into_iter() {
            self.push_arg(a)?
        }
        Ok(())
    }

    /// Add a this arguments.
    pub fn this<T>(&mut self, this: T) -> Result<()>
    where
        T: IntoJs<'js>,
    {
        self.this = Some(this.into_js(&self.ctx)?);
        Ok(())
    }

    /// Replace the this value with 'Undefined' and return the original value.
    pub fn take_this(&mut self) -> Value<'js> {
        self.this
            .take()
            .unwrap_or_else(|| Value::new_undefined(self.ctx.clone()))
    }

    #[inline]
    fn raw_this(&self) -> vm::Value {
        self.this
            .as_ref()
            .map_or(vm::Value::UNDEFINED, Value::as_js_value)
    }

    /// Calls `f` with the engine's values, which are kept alive by `self`.
    #[inline]
    fn with_raw<R>(&self, f: impl FnOnce(&[vm::Value]) -> R) -> R {
        match &self.args {
            ArgsSlice::Stack(slots, len) => {
                let mut raw = [vm::Value::UNDEFINED; ARGS_ON_STACK];
                for (raw, slot) in raw.iter_mut().zip(&slots[..*len]) {
                    *raw = slot
                        .as_ref()
                        .map_or(vm::Value::UNDEFINED, Value::as_js_value);
                }
                f(&raw[..*len])
            }
            ArgsSlice::Heap(list) => {
                // The handles are roots, so that this vector is invisible to
                // the collector does no harm.
                let raw: Vec<_> = list.iter().map(Value::as_js_value).collect();
                f(&raw)
            }
        }
    }

    /// Call a function with the current set of arguments.
    pub fn apply<R>(self, func: &Function<'js>) -> Result<R>
    where
        R: FromJs<'js>,
    {
        let this = self.raw_this();
        let value = self.with_raw(|args| call(func, this, args))?;
        R::from_js(&self.ctx, value)
    }

    pub fn defer(self, func: Function<'js>) -> Result<()> {
        let (function, this) = (func.as_js_value(), self.raw_this());
        self.with_raw(|args| {
            self.ctx.in_realm(|rt| {
                let realm = rt.realm;
                rt.enqueue(Job::Method {
                    function,
                    this,
                    args: args.to_vec(),
                    realm,
                });
            });
        });
        Ok(())
    }

    pub fn construct<R>(self, constructor: &Constructor<'js>) -> Result<R>
    where
        R: FromJs<'js>,
    {
        let constructor = constructor.as_js_value();
        let new_target = match self.raw_this() {
            vm::Value::UNDEFINED => constructor,
            this => this,
        };
        let value = self.with_raw(|args| {
            self.ctx
                .run_value(|rt| rt.construct(constructor, args, new_target))
        })?;
        R::from_js(&self.ctx, value)
    }
}

/// Calls a function in the realm of its context.
#[inline]
fn call<'js>(function: &Function<'js>, this: vm::Value, args: &[vm::Value]) -> Result<Value<'js>> {
    let callee = function.as_js_value();
    function.ctx().run_value(|rt| rt.call(callee, this, args))
}

/// A trait for converting values into arguments.
pub trait IntoArg<'js>: Sized {
    /// Whether this is always one argument, and `into_value` gives it.
    #[doc(hidden)]
    const IS_VALUE: bool = false;
    #[doc(hidden)]
    fn into_value(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        unreachable!("only for what is a value")
    }

    /// The number of arguments this value produces.
    fn num_args(&self) -> usize;

    /// Convert the value into an argument.
    fn into_arg(self, args: &mut Args<'js>) -> Result<()>;
}

/// A trait for converting a tuple of values into a list arguments.
pub trait IntoArgs<'js> {
    /// The number of arguments this value produces.
    fn num_args(&self) -> usize;

    /// Convert the value into an argument.
    fn into_args(self, args: &mut Args<'js>) -> Result<()>;

    fn apply<R>(self, function: &Function<'js>) -> Result<R>
    where
        R: FromJs<'js>,
        Self: Sized,
    {
        let mut args = Args::new(function.ctx().clone(), self.num_args());
        self.into_args(&mut args)?;
        args.apply(function)
    }

    fn defer<R>(self, function: Function<'js>) -> Result<()>
    where
        Self: Sized,
    {
        let mut args = Args::new(function.ctx().clone(), self.num_args());
        self.into_args(&mut args)?;
        args.defer(function)
    }

    fn construct<R>(self, function: &Constructor<'js>) -> Result<()>
    where
        Self: Sized,
    {
        let mut args = Args::new(function.ctx().clone(), self.num_args());
        self.into_args(&mut args)?;
        args.construct(function)
    }
}

impl<'js, T: IntoJs<'js>> IntoArg<'js> for T {
    const IS_VALUE: bool = true;
    #[inline]
    fn into_value(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        self.into_js(ctx)
    }
    fn num_args(&self) -> usize {
        1
    }

    fn into_arg(self, args: &mut Args<'js>) -> Result<()> {
        args.push_arg(self)
    }
}

impl<'js, T: IntoJs<'js>> IntoArg<'js> for This<T> {
    fn num_args(&self) -> usize {
        0
    }

    fn into_arg(self, args: &mut Args<'js>) -> Result<()> {
        args.this(self.0)
    }
}

impl<'js, T: IntoJs<'js>> IntoArg<'js> for Opt<T> {
    fn num_args(&self) -> usize {
        self.0.is_some() as usize
    }

    fn into_arg(self, args: &mut Args<'js>) -> Result<()> {
        if let Some(x) = self.0 {
            args.push_arg(x)?
        }
        Ok(())
    }
}

impl<'js, T: IntoJs<'js>> IntoArg<'js> for Rest<T> {
    fn num_args(&self) -> usize {
        self.0.len()
    }

    fn into_arg(self, args: &mut Args<'js>) -> Result<()> {
        args.push_args(self.0)
    }
}

impl<'js, T: IntoArgs<'js>> IntoArg<'js> for Flat<T> {
    fn num_args(&self) -> usize {
        self.0.num_args()
    }

    fn into_arg(self, args: &mut Args<'js>) -> Result<()> {
        self.0.into_args(args)
    }
}

macro_rules! impl_into_args {
    ($($t:ident),*) => {
        #[allow(non_snake_case)]
        impl<'js $(,$t)*> IntoArgs<'js> for ($($t,)*)
        where
            $($t : IntoArg<'js>,)*
        {
            fn num_args(&self) -> usize{
                let ($(ref $t,)*) = *self;
                0 $(+ $t.num_args())*
            }

            fn into_args(self, _args: &mut Args<'js>) -> Result<()>{
                let ($($t,)*) = self;
                $($t.into_arg(_args)?;)*
                Ok(())
            }

            #[inline]
            fn apply<R>(self, function: &Function<'js>) -> Result<R>
            where
                R: FromJs<'js>,
            {
                let ctx = function.ctx();
                if const { true $(&& $t::IS_VALUE)* } {
                    let ($($t,)*) = self;
                    // The handles keep the values alive.
                    $(let $t = $t.into_value(ctx)?;)*
                    let args = [$($t.as_js_value()),*];
                    let value = call(function, vm::Value::UNDEFINED, &args)?;
                    return R::from_js(ctx, value);
                }
                let mut args = Args::new(ctx.clone(), IntoArgs::num_args(&self));
                self.into_args(&mut args)?;
                args.apply(function)
            }
        }
    };
}

impl_into_args!();
impl_into_args!(A);
impl_into_args!(A, B);
impl_into_args!(A, B, C);
impl_into_args!(A, B, C, D);
impl_into_args!(A, B, C, D, E);
impl_into_args!(A, B, C, D, E, F);
impl_into_args!(A, B, C, D, E, F, G);
