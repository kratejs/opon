use crate::{Ctx, Error, FromJs, IntoJs, JsLifetime, Result, Value};
use core::{
    fmt,
    hash::{Hash, Hasher},
    mem::{self, ManuallyDrop},
};
use opon_vm::host::Handles;

/// A wrapper for JavaScript values to carry them out of scope.
///
/// [`Context::with`](crate::Context::with) binds values to the lifetime of its
/// closure. This type keeps a value alive for any time, but nothing can be done
/// with it until it is restored. It may outlive its runtime; the value is then
/// gone, and nobody can ask for it.
///
/// ```
/// use opon::{Context, Function, Persistent, Runtime};
///
/// let rt = Runtime::new().unwrap();
/// let ctx = Context::full(&rt).unwrap();
/// let add: Persistent<Function<'static>> = ctx.with(|ctx| {
///     let add: Function = ctx.eval("(a, b) => a + b").unwrap();
///     Persistent::save(&ctx, add)
/// });
/// ctx.with(|ctx| {
///     let add = add.restore(&ctx).unwrap();
///     assert_eq!(add.call::<_, i32>((2, 3)).unwrap(), 5);
/// });
/// ```
///
/// Do not keep one inside something that the runtime owns, such as a closure
/// or a class: that is a cycle the garbage collector does not see. Store the
/// value itself there.
///
/// Two are equal if their values are. With the feature `parallel`, values cannot
/// be looked at without the runtime's lock, and only clones are equal.
pub struct Persistent<T>(Holder<T>);

/// Tells runtimes apart. Never followed.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Id(*const Handles);

#[cfg(not(feature = "parallel"))]
#[derive(Clone, PartialEq, Eq, Hash)]
struct Holder<T> {
    id: Id,
    value: T,
}
#[cfg(not(feature = "parallel"))]
impl<T> Holder<T> {
    fn new(ctx: &Ctx<'_>, value: T) -> Self {
        Holder {
            id: Id(ctx.handles()),
            value,
        }
    }
    fn id(&self) -> Id {
        self.id
    }
    fn take(self) -> T
    where
        T: Clone,
    {
        self.value
    }
}

#[cfg(feature = "parallel")]
use shared::Holder;
#[cfg(feature = "parallel")]
mod shared {
    use super::Id;
    use crate::{Ctx, Ref, runtime::raw::Deferred};
    use core::hash::{Hash, Hasher};
    use core::mem::ManuallyDrop;
    use std::sync::Arc;

    pub(super) struct Holder<T>(Ref<Inner<T>>);
    struct Inner<T> {
        id: Id,
        /// Only touched by who holds the runtime's lock.
        value: ManuallyDrop<T>,
        deferred: Arc<Deferred>,
    }

    // SAFETY: `value` is only used with the runtime locked: `restore` has a
    // `Ctx`, and dropping it is left to the holder of the lock. The bound is for
    // what is in there besides handles, which are `Send` for this very lifetime.
    unsafe impl<T: Send> Send for Inner<T> {}
    // SAFETY: as above.
    unsafe impl<T: Send> Sync for Inner<T> {}

    impl<T> Drop for Inner<T> {
        fn drop(&mut self) {
            // SAFETY: not used again.
            self.deferred
                .dispose(unsafe { ManuallyDrop::take(&mut self.value) });
        }
    }

    impl<T> Holder<T> {
        #[allow(clippy::arc_with_non_send_sync)]
        pub fn new(ctx: &Ctx<'_>, value: T) -> Self {
            Holder(Ref::new(Inner {
                id: Id(ctx.handles()),
                value: ManuallyDrop::new(value),
                deferred: ctx.get_runtime_opaque().deferred().clone(),
            }))
        }
        pub fn id(&self) -> Id {
            self.0.id
        }
        /// The caller holds the runtime's lock.
        pub fn take(self) -> T
        where
            T: Clone,
        {
            T::clone(&self.0.value)
        }
    }
    impl<T> Clone for Holder<T> {
        fn clone(&self) -> Self {
            Holder(self.0.clone())
        }
    }
    impl<T> PartialEq for Holder<T> {
        fn eq(&self, other: &Self) -> bool {
            Ref::ptr_eq(&self.0, &other.0)
        }
    }
    impl<T> Eq for Holder<T> {}
    impl<T> Hash for Holder<T> {
        fn hash<H: Hasher>(&self, state: &mut H) {
            Ref::as_ptr(&self.0).hash(state)
        }
    }
}

impl<T: Clone> Clone for Persistent<T> {
    fn clone(&self) -> Self {
        Persistent(self.0.clone())
    }
}
impl<T: PartialEq> PartialEq for Persistent<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<T: Eq> Eq for Persistent<T> {}
impl<T: Hash> Hash for Persistent<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state)
    }
}

impl<T> fmt::Debug for Persistent<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Persistent")
            .field("rt", &self.0.id().0)
            .finish_non_exhaustive()
    }
}

/// Changes the lifetime of a value.
///
/// # Safety
/// The runtime is locked for the new lifetime, or nothing is done with the
/// value.
unsafe fn change_lifetime<'from, 'to, T: JsLifetime<'from>>(value: T) -> T::Changed<'to> {
    const {
        // The types cannot be compared here, but an implementation that gets
        // it wrong is likely to fail this.
        assert!(size_of::<T>() == size_of::<T::Changed<'to>>());
        assert!(align_of::<T>() == align_of::<T::Changed<'to>>());
    }
    let value = ManuallyDrop::new(value);
    // SAFETY: the contract of `JsLifetime` is that only the lifetime differs.
    unsafe { mem::transmute_copy::<ManuallyDrop<T>, T::Changed<'to>>(&value) }
}

impl<T> Persistent<T> {
    /// Save the value of an arbitrary type
    #[inline]
    pub fn save<'js>(ctx: &Ctx<'js>, val: T) -> Persistent<T::Changed<'static>>
    where
        T: JsLifetime<'js>,
    {
        // SAFETY: it is put away.
        let value = unsafe { change_lifetime::<'js, 'static, T>(val) };
        Persistent(Holder::new(ctx, value))
    }

    /// Restore the value of an arbitrary type
    #[inline]
    pub fn restore<'js>(self, ctx: &Ctx<'js>) -> Result<T::Changed<'js>>
    where
        T: JsLifetime<'static> + Clone,
    {
        if self.0.id() != Id(ctx.handles()) {
            return Err(Error::UnrelatedRuntime);
        }
        // SAFETY: only the lifetime differs. The lock is held for `'js`.
        Ok(unsafe { change_lifetime::<'static, 'js, T>(self.0.take()) })
    }
}

impl<'js, T, R> FromJs<'js> for Persistent<R>
where
    R: JsLifetime<'static, Changed<'js> = T>,
    T: JsLifetime<'js, Changed<'static> = R> + FromJs<'js>,
{
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Persistent<R>> {
        let value = T::from_js(ctx, value)?;
        Ok(Persistent::save(ctx, value))
    }
}

impl<'js, T> IntoJs<'js> for Persistent<T>
where
    T: JsLifetime<'static> + Clone,
    T::Changed<'js>: IntoJs<'js>,
{
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        self.restore(ctx)?.into_js(ctx)
    }
}

#[cfg(test)]
mod test {
    use crate::*;

    #[test]
    #[should_panic(expected = "UnrelatedRuntime")]
    fn different_runtime() {
        let rt1 = Runtime::new().unwrap();
        let ctx = Context::full(&rt1).unwrap();

        let persistent_v = ctx.with(|ctx| {
            let v: Value = ctx.eval("1").unwrap();
            Persistent::save(&ctx, v)
        });

        let rt2 = Runtime::new().unwrap();
        let ctx = Context::full(&rt2).unwrap();
        ctx.with(|ctx| {
            let _ = persistent_v.clone().restore(&ctx).unwrap();
        });
    }

    #[test]
    fn different_context() {
        let rt1 = Runtime::new().unwrap();
        let ctx1 = Context::full(&rt1).unwrap();
        let ctx2 = Context::full(&rt1).unwrap();

        let persistent_v = ctx1.with(|ctx| {
            let v: Object = ctx.eval("({ a: 1 })").unwrap();
            Persistent::save(&ctx, v)
        });

        std::mem::drop(ctx1);

        ctx2.with(|ctx| {
            let obj: Object = persistent_v.clone().restore(&ctx).unwrap();
            assert_eq!(obj.get::<_, i32>("a").unwrap(), 1);
        });
    }

    #[test]
    fn persistent_function() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        let func = ctx.with(|ctx| {
            let func: Function = ctx.eval("a => a + 1").unwrap();
            Persistent::save(&ctx, func)
        });

        let res: i32 = ctx.with(|ctx| {
            let func = func.clone().restore(&ctx).unwrap();
            func.call((2,)).unwrap()
        });
        assert_eq!(res, 3);

        let ctx2 = Context::full(&rt).unwrap();
        let res: i32 = ctx2.with(|ctx| {
            let func = func.restore(&ctx).unwrap();
            func.call((0,)).unwrap()
        });
        assert_eq!(res, 1);
    }

    #[test]
    fn persistent_value() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        let persistent_v = ctx.with(|ctx| {
            let v: Value = ctx.eval("1").unwrap();
            Persistent::save(&ctx, v)
        });

        ctx.with(|ctx| {
            let v = persistent_v.clone().restore(&ctx).unwrap();
            ctx.globals().set("v", v).unwrap();
            let eq: Value = ctx.eval("v == 1").unwrap();
            assert!(eq.as_bool().unwrap());
        });
    }
}
