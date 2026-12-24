//! # Embedding Opon
//!
//! Opon runs JavaScript, and TypeScript by erasing its types, in pure Rust.
//! This crate is its interface for Rust programs. It follows that of
//! [`rquickjs`](https://docs.rs/rquickjs) closely: porting a program is mostly
//! a matter of changing the crate's name. See `docs/rquickjs.md` for a table
//! of every item.
//!
//! ```
//! use opon::{Context, Function, Runtime};
//!
//! # fn main() -> opon::Result<()> {
//! let runtime = Runtime::new()?;
//! let context = Context::full(&runtime)?;
//! context.with(|ctx| {
//!     let double = Function::new(ctx.clone(), |n: i32| n * 2)?;
//!     ctx.globals().set("double", double)?;
//!     let n: i32 = ctx.eval("double(20) + 2")?;
//!     assert_eq!(n, 42);
//!     Ok(())
//! })
//! # }
//! ```
//!
//! ## Memory
//!
//! Every value type here is a *handle*. It keeps its value alive wherever it
//! is stored: in a `Vec`, in a closure, in a future. The lifetime `'js` ties it
//! to its runtime; use [`Persistent`] to keep a value beyond
//! [`Context::with`].
//!
//! Rust data can become part of the JavaScript heap: instances of a
//! [`Class`], and functions made from closures. If such data holds handles that
//! lead back to itself, the collector can only free the cycle when it is told
//! about them. Classes do that through [`Trace`](class::Trace), usually
//! derived. A closure cannot be looked into, so what it captures stays alive as
//! long as the closure does; a cycle through one is freed only with the
//! runtime. Use [`Function::new_traced`] for closures that may be part of
//! one.
//!
//! ## Features
//!
//! | feature | what it adds |
//! |---|---|
//! | `jit` (default) | compiles hot code to machine code |
//! | `intl` (default) | `Intl` with its locale data, most of the engine's size |
//! | `intl-full` | data for all locales of CLDR, not only the well covered ones |
//! | `macro` | the attribute and derive macros |
//! | `loader` | module loaders and resolvers |
//! | `futures` | [`AsyncRuntime`], promises as futures and the other way round |
//! | `parallel` | runtimes that can be sent to and shared between threads |
//! | `std` | the modules `std`, `os` and `bjson` of quickjs-ng; run their timers with `Runtime::run_event_loop` |
//! | `serde` | conversions through serde: see the module `serde` |
//! | `chrono`, `either`, `indexmap`, `half`, `bytes`, `hashbrown`, `phf` | conversions for the types of these crates |
//! | `full`, `full-async` | all of the above but `jit`, `intl`, `parallel` and `std`; without and with `futures` |

#![allow(
    clippy::needless_lifetimes,
    clippy::uninlined_format_args,
    clippy::doc_lazy_continuation
)]
#![allow(
    clippy::missing_safety_doc,
    clippy::wrong_self_convention,
    clippy::type_complexity
)]
// An elided `'js` could shrink to the lifetime of a borrow, which every runtime
// has: then values of two runtimes could be mixed.
#![deny(mismatched_lifetime_syntaxes)]

#[doc(hidden)]
pub extern crate alloc;

pub(crate) use alloc::string::String as StdString;
pub(crate) use core::result::Result as StdResult;

mod dump;
mod js_lifetime;
pub mod markers;
mod module_host;
mod persistent;
mod result;
mod safe_ref;
pub mod serialize;
#[cfg(feature = "std")]
mod std_modules;
mod util;
mod value;
pub(crate) use safe_ref::*;
pub mod runtime;
pub use runtime::{JobError, Runtime};
pub mod context;
pub use context::{Context, Ctx};
pub mod class;
pub use class::Class;
pub use js_lifetime::JsLifetime;
pub use persistent::Persistent;
pub use result::{CatchResultExt, CaughtError, CaughtResult, Error, Result, ThrowResultExt};
pub use value::{
    Array, Atom, BigInt, CString, CStringEncoding, Coerced, Constructor, Exception, Filter,
    FromAtom, FromIteratorJs, FromJs, Function, IntoAtom, IntoJs, IteratorJs, Module, Null, Object,
    Promise, Proxy, String, Symbol, Type, Undefined, Utf8, Value, WriteOptions,
    WriteOptionsEndianness, Wtf8, array, atom, convert, function, module, object, promise, proxy,
};
pub use value::{
    ArrayBuffer, ArrayBufferSource, Iterable, IterableFn, JsIterator, TypedArray, U8Clamped,
};

#[cfg(feature = "loader")]
pub mod loader;
#[cfg(feature = "serde")]
pub mod serde;

#[cfg(feature = "futures")]
pub use context::AsyncContext;
#[cfg(feature = "futures")]
pub use runtime::AsyncRuntime;

#[cfg(feature = "macro")]
pub use opon_macro::{FromJs, IntoJs, JsLifetime, class, embed, exotic, function, methods, module};

/// The engine itself, for what this crate does not cover. Unlike the rest of
/// this crate it is not a stable interface.
///
/// It is also not a safe one, although few of its functions are marked
/// `unsafe`: its values are plain addresses, which the collector only knows
/// about while they are on the stack or in the heap. Treat every use as you
/// would treat `unsafe` code. Nothing of this crate hands out such a value
/// without `unsafe`.
pub use opon_vm as vm;

#[cfg(feature = "phf")]
#[doc(hidden)]
pub mod phf {
    pub use phf::*;
}

pub mod prelude {
    //! A group of often used types.
    pub use crate::{
        JsLifetime,
        context::Ctx,
        convert::{Coerced, FromAtom, FromIteratorJs, FromJs, IntoAtom, IntoJs, IteratorJs, List},
        function::{
            Exhaustive, Flat, Func, FuncArg, IntoArg, IntoArgs, MutFn, OnceFn, Opt, Rest, This,
        },
        result::{CatchResultExt, ThrowResultExt},
    };
    #[cfg(feature = "futures")]
    pub use crate::{
        function::Async,
        promise::{Promise, Promised},
    };
}

#[cfg(test)]
pub(crate) fn test_with<F, R>(func: F) -> R
where
    F: FnOnce(Ctx) -> R,
{
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    ctx.with(func)
}

/// The examples of the README, as tests.
#[cfg(all(doctest, feature = "macro", feature = "futures"))]
#[doc = include_str!("../README.md")]
struct Readme;
