//! How machine code calls Rust functions.
//!
//! Machine code for x86-64 follows the System V convention on every system.
//! Windows has another one, in which it would have to be written twice, so the
//! functions it calls are the ones that adapt: `#[machine]` declares them.
//! Elsewhere they are `extern "C"`.
//!
//! An [`Address`] is the only way to give a function to the code generators,
//! and can only be made from a function of the right convention. As `"C"` and
//! `"sysv64"` are different types on Linux too, a function without `#[machine]`
//! does not compile on any x86-64 system, though it would work on some.
//!
//! What a sysv64 function may change on Windows although Windows code keeps it
//! (rdi, rsi, xmm6 to xmm15) is saved by the compiler where Rust calls machine
//! code, because `Stubs::enter` has a type of this module.

use crate::native::Go;
use crate::runtime::Runtime;
use opon_bytecode::isa::Instr;
pub use opon_machine::machine;

/// Where a function that machine code calls is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Address(usize);

impl Address {
    /// To be put into a register.
    #[inline(always)]
    pub fn word(self) -> u64 {
        self.0 as u64
    }
}

macro_rules! convention {
    ($abi:literal: $($pointer:ident $of:ident ($($arg:ident)*),)*) => {
        $(
            /// A function that machine code calls, or machine code itself.
            pub type $pointer<$($arg,)* R> = unsafe extern $abi fn($($arg),*) -> R;
        )*
        /// By the number of arguments: `Address::of2(native::step)`.
        impl Address {
            $(#[inline(always)]
            pub fn $of<$($arg,)* R>(function: $pointer<$($arg,)* R>) -> Address {
                Address(function as usize)
            })*
        }
    };
}
macro_rules! functions {
    ($abi:literal) => {
        /// Does an instruction, and returns 0 or where to go on.
        pub type Helper = unsafe extern $abi fn(&mut Runtime, *const Instr) -> *const u8;
        /// Also gets the address that a callee returns to.
        pub type CallHelper = unsafe extern $abi fn(&mut Runtime, *const Instr, *const u8) -> Go;
        convention! { $abi:
            Fn1 of1(A), Fn2 of2(A B), Fn3 of3(A B C), Fn4 of4(A B C D), Fn5 of5(A B C D E),
            Fn6 of6(A B C D E F),
        }
    };
}
#[cfg(target_arch = "x86_64")]
functions!("sysv64");
#[cfg(not(target_arch = "x86_64"))]
functions!("C");
