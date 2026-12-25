//! The Opon virtual machine: values, garbage collector, object model,
//! interpreter and built-in objects.
//!
//! Start with `runtime` and `realm`. Built-ins are in `builtins`; everything
//! they need is on [`Runtime`].

pub mod access;
pub mod arguments;
pub mod bigint;
pub mod builtins;
mod caller;
pub mod cell;
pub mod code;
pub mod convert;
mod decorators;
pub mod elem;
pub mod embed;
pub mod error;
pub mod eval;
pub mod function;
pub mod heap;
pub mod host;
pub mod host_events;
pub mod hosted;
pub mod interp;
pub mod iterate;
pub mod lazy;
pub mod machine;
pub mod module;
pub mod names;
pub mod native;
pub mod object;
pub mod ops;
pub mod primitive;
pub mod promise;
pub mod props;
pub mod proxy;
pub mod realm;
pub mod runtime;
pub mod runtime_fn;
pub mod scope;
pub mod serialize;
pub mod shape;
pub mod shared;
pub mod simple;
pub mod sparse;
pub mod stack;
pub mod string;
pub mod symbol;
pub mod typed_array;
pub mod value;
mod waiters;

pub use function::Args;
pub use object::{List, Object};
pub use opon_num::bigint as num;
pub use runtime::{Result, Runtime, Throw};
pub use string::JsString;
pub use symbol::{PropertyKey, Symbol};
pub use value::Value;
