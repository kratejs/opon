use crate::{Context, Ctx};

/// Uses several contexts of one runtime at the same time, so that values can
/// be passed between them.
///
/// ```
/// use opon::{Context, Runtime, Value, context::MultiWith};
///
/// let rt = Runtime::new().unwrap();
/// let (a, b) = (Context::full(&rt).unwrap(), Context::full(&rt).unwrap());
/// (&a, &b).with(|(a, b)| {
///     let list: Value = a.eval("[1, 2, 3]").unwrap();
///     b.globals().set("list", list).unwrap();
///     assert_eq!(b.eval::<i32, _>("list.length").unwrap(), 3);
/// });
/// ```
pub trait MultiWith {
    /// The same number of [`Ctx`].
    type Arg<'js>;

    /// Use multiple contexts together.
    ///
    /// # Panics
    /// If the contexts are of separate runtimes, or their runtime is in use.
    fn with<R, F: for<'js> FnOnce(Self::Arg<'js>) -> R>(self, f: F) -> R;
}

fn same_runtime(a: &Context, b: &Context) {
    assert!(
        crate::Ref::ptr_eq(&a.runtime().inner, &b.runtime().inner),
        "tried to use contexts of different runtimes together"
    );
}

/// # Safety
/// The context's runtime is the one that `_locked` belongs to.
unsafe fn ctx_of<'js>(context: &Context, _locked: &Ctx<'js>) -> Ctx<'js> {
    // SAFETY: by the contract, the lock is held for the lifetime.
    unsafe { Ctx::from_handle_dup(context.as_raw()) }
}

macro_rules! ctx_type {
    ($name:ident) => { Ctx<'js> };
}

macro_rules! impl_multi {
    ($first:ident $($rest:ident)*) => {
        impl MultiWith for (&Context, $(impl_multi!(@context $rest),)*) {
            type Arg<'js> = (Ctx<'js>, $(ctx_type!($rest),)*);

            #[allow(non_snake_case)]
            fn with<R, F: for<'js> FnOnce(Self::Arg<'js>) -> R>(self, f: F) -> R {
                let ($first, $($rest,)*) = self;
                $(same_runtime($first, $rest);)*
                $first.with(|ctx| {
                    // SAFETY: they have the same runtime.
                    $(let $rest = unsafe { ctx_of($rest, &ctx) };)*
                    f((ctx, $($rest,)*))
                })
            }
        }
    };
    (@context $name:ident) => { &Context };
}
impl_multi!(A);
impl_multi!(A B);
impl_multi!(A B C);
impl_multi!(A B C D);
impl_multi!(A B C D E);
impl_multi!(A B C D E G);
impl_multi!(A B C D E G H);
impl_multi!(A B C D E G H I);

impl MultiWith for &[Context] {
    type Arg<'js> = Vec<Ctx<'js>>;

    fn with<R, F: for<'js> FnOnce(Self::Arg<'js>) -> R>(self, f: F) -> R {
        let Some(first) = self.first() else {
            return f(Vec::new());
        };
        self.iter().for_each(|c| same_runtime(first, c));
        // SAFETY: they have the same runtime.
        first.with(|ctx| f(self.iter().map(|c| unsafe { ctx_of(c, &ctx) }).collect()))
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::{Runtime, Value};

    #[test]
    fn values_cross() {
        let rt = Runtime::new().unwrap();
        let all: Vec<_> = (0..3).map(|_| Context::full(&rt).unwrap()).collect();
        all.as_slice().with(|all| {
            for ctx in &all {
                ctx.eval::<(), _>("globalThis.n = 0").unwrap();
            }
            let f: Value = all[0].eval("() => ++n").unwrap();
            all[1].globals().set("f", f).unwrap();
            assert_eq!(all[1].eval::<i32, _>("f(); f() * 10 + n").unwrap(), 20);
            assert_eq!(all[0].eval::<i32, _>("n").unwrap(), 2);
        });
    }

    #[test]
    #[should_panic(expected = "different runtimes")]
    fn unrelated_runtimes() {
        let (a, b) = (Runtime::new().unwrap(), Runtime::new().unwrap());
        let (a, b) = (Context::full(&a).unwrap(), Context::full(&b).unwrap());
        (&a, &b).with(|_| ());
    }
}
