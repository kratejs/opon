use super::JsClass;
use crate::{Atom, Class, Ctx, Module, Value, markers::Invariant};
use core::cell::UnsafeCell;
use opon_vm::host;

#[cfg(feature = "either")]
use either::{Either, Left, Right};

/// A trait for classes for tracing references to JavaScript objects.
///
/// Rust data that belongs to an object reports the values it holds, each exactly once. A value
/// that is not reported stays alive as long as the data does, so a cycle through it leaks until
/// the runtime ends. A value that is reported more often than it is held, or that is held by
/// somebody else, may be collected too early: its handles then refer to some other value.
/// Neither is unsound.
///
/// `trace` is called during garbage collection. Using the runtime there panics.
pub trait Trace<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>);
}

/// An object used for tracing references
#[derive(Clone, Copy)]
pub struct Tracer<'a, 'js> {
    /// Shared by all copies of a tracer; each call borrows it for a moment.
    inner: &'a UnsafeCell<host::Tracer<'a>>,
    _inv: Invariant<'js>,
}

impl<'a, 'js> Tracer<'a, 'js> {
    pub(crate) fn new(inner: &'a mut host::Tracer) -> Self {
        let inner = UnsafeCell::from_mut(inner);
        Self {
            // SAFETY: only the lifetime inside changes. The shorter one is
            // never given to anybody.
            inner: unsafe { &*(inner as *const UnsafeCell<host::Tracer>).cast() },
            _inv: Invariant::new(),
        }
    }

    /// Mark a value as being reachable from the current traced object.
    pub fn mark(self, value: &Value<'js>) {
        self.mark_ctx(value.ctx());
        if let Some(slot) = value.heap_slot() {
            // SAFETY: reporting a slot calls nobody.
            unsafe { (*self.inner.get()).slot(slot) };
        }
    }

    /// Mark the ctx object, this function should be called on any bare ctx objects.
    pub fn mark_ctx(self, ctx: &Ctx<'js>) {
        // SAFETY: as `mark`.
        unsafe { (*self.inner.get()).realm(ctx.handle()) };
    }
}

impl<'js> Trace<'js> for Value<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        tracer.mark(self);
    }
}

impl<'js> Trace<'js> for Ctx<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        tracer.mark_ctx(self);
    }
}

impl<'js, T> Trace<'js> for Class<'js, T>
where
    T: JsClass<'js>,
{
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.0.trace(tracer)
    }
}

impl<'js, T> Trace<'js> for Module<'js, T> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        tracer.mark(self.as_value());
    }
}

impl<'js, T> Trace<'js> for Option<T>
where
    T: Trace<'js>,
{
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        if let Some(inner) = &self {
            inner.trace(tracer);
        }
    }
}

impl<'js> Trace<'js> for Atom<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        tracer.mark(self.as_handle());
    }
}

impl<'js> Trace<'js> for crate::Constructor<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.0.trace(tracer)
    }
}

impl<'js> Trace<'js> for crate::Proxy<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.0.trace(tracer)
    }
}

impl<'js, T> Trace<'js> for crate::TypedArray<'js, T> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.as_value().trace(tracer)
    }
}

#[cfg(feature = "either")]
impl<'js, L, R> Trace<'js> for Either<L, R>
where
    L: Trace<'js>,
    R: Trace<'js>,
{
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        match self {
            Left(l) => l.trace(tracer),
            Right(r) => r.trace(tracer),
        }
    }
}

macro_rules! trace_impls {

    (primitive: $( $(#[$meta:meta])* $($type:ident)::+$(<$lt:lifetime>)?,)*) => {
        $(
        $(#[$meta])*
        impl<'js> Trace<'js> for $($type)::*$(<$lt>)*{
            fn trace<'a>(&self, _tracer: Tracer<'a,'js>) { }
        }
        )*
    };

    (base: $( $(#[$meta:meta])* $($type:ident)::+,)*) => {
        $(
        $(#[$meta])*
        impl<'js> Trace<'js> for $($type)::*<'js>{
            fn trace<'a>(&self, tracer: Tracer<'a,'js>) {
                self.as_value().trace(tracer)
            }
        }
        )*
    };

    (rc: $($($type:ident)::+,)*) => {
        $(
            /// Traced only if this is the sole reference: values that others
            /// share do not belong to this data.
            impl<'js, T> Trace<'js> for $($type)::*<T>
            where
            T: Trace<'js>,
            {
                fn trace<'a>(&self, tracer: Tracer<'a,'js>) {
                    if $($type)::*::strong_count(self) == 1 {
                        let this: &T = self;
                        this.trace(tracer);
                    }
                }
            }
        )*
    };

    (tup: $($($type:ident)*,)*) => {
        $(
            impl<'js, $($type),*> Trace<'js> for ($($type,)*)
            where
            $($type: Trace<'js>,)*
            {
                #[allow(non_snake_case)]
                fn trace<'a>(&self, _tracer: Tracer<'a,'js>) {
                    let ($($type,)*) = &self;
                    $($type.trace(_tracer);)*
                }
            }
        )*
    };

    (list: $($(#[$meta:meta])* $($type:ident)::+ $({$param:ident})*,)*) => {
        $(
            $(#[$meta])*
            impl<'js, T $(,$param)*> Trace<'js> for $($type)::*<T $(,$param)*>
            where
            T: Trace<'js>,
            {
                fn trace<'a>(&self, tracer: Tracer<'a,'js>) {
                    for item in self.iter() {
                        item.trace(tracer);
                    }
                }
            }
        )*
    };

    (map: $($(#[$meta:meta])* $($type:ident)::+ $({$param:ident})*,)*) => {
        $(
            $(#[$meta])*
            impl<'js, K, V $(,$param)*> Trace<'js> for $($type)::*<K, V $(,$param)*>
            where
            K: Trace<'js>,
            V: Trace<'js>,
            {
                fn trace<'a>(&self, tracer: Tracer<'a,'js>) {
                    for (key,item) in self.iter() {
                        key.trace(tracer);
                        item.trace(tracer);
                    }
                }
            }
        )*
    };
}

trace_impls! {
    primitive:
    u8,u16,u32,u64,usize,
    i8,i16,i32,i64,isize,
    f32,f64,
    bool,char,
    alloc::string::String,
}

trace_impls! {
    base:
    crate::Object,
    crate::Array,
    crate::Function,
    crate::BigInt,
    crate::Symbol,
    crate::Exception,
    crate::String,
    crate::Promise,
    crate::ArrayBuffer,
}

impl<'js, T: Trace<'js> + ?Sized> Trace<'js> for alloc::boxed::Box<T> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        let this: &T = self;
        this.trace(tracer);
    }
}

trace_impls! {
    rc:
    alloc::rc::Rc,
    alloc::sync::Arc,
}

trace_impls! {
    tup:
    ,
    A,
    A B,
    A B C,
    A B C D,
    A B C D E,
    A B C D E F,
    A B C D E F G,
    A B C D E F G H,
    A B C D E F G H I,
    A B C D E F G H I J,
    A B C D E F G H I J K,
    A B C D E F G H I J K L,
    A B C D E F G H I J K L M,
    A B C D E F G H I J K L M N,
    A B C D E F G H I J K L M N O,
    A B C D E F G H I J K L M N O P,
}

trace_impls! {
    list:
    alloc::vec::Vec,
    alloc::collections::VecDeque,
    alloc::collections::LinkedList,
    std::collections::HashSet {S},
    alloc::collections::BTreeSet,
    #[cfg(feature = "indexmap")]
    indexmap::IndexSet {S},
}

trace_impls! {
    map:
    std::collections::HashMap {S},
    alloc::collections::BTreeMap,
    #[cfg(feature = "indexmap")]
    indexmap::IndexMap {S},
}
