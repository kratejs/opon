//! Machine code for hot regular expressions, from the bytecode of
//! `opon-regexp`. `flow` finds out what is known beforehand and is the same for
//! every processor; `x64` makes the code. See `opon_regexp::native` for how it
//! is called.

mod classify;
mod flow;
mod set;
mod x64;

/// The assembler. `x64` is written for x86-64 and works with one for ARM64 that
/// has the same operations.
#[cfg(target_arch = "aarch64")]
use crate::a64::like_x64 as machine;
#[cfg(target_arch = "x86_64")]
use crate::asm as machine;

use crate::memory::CodeMemory;
use opon_regexp::Regex;
use opon_regexp::native::{Code, Compiler, MatchFn, Op};
use std::cell::RefCell;
use std::rc::Rc;

/// Larger programs stay with the interpreter: finding out about them takes time
/// that grows faster than they do.
const MAX_OPS: usize = 1500;
const MAX_REGISTERS: usize = 512;

pub struct Native {
    memory: Rc<RefCell<CodeMemory>>,
}

impl Native {
    /// None if the processor lacks something that the code uses.
    pub fn new() -> Option<Native> {
        #[cfg(target_arch = "x86_64")]
        let able = std::is_x86_feature_detected!("avx2")
            && std::is_x86_feature_detected!("bmi1")
            && std::is_x86_feature_detected!("bmi2");
        // Every ARM64 processor has the vectors.
        #[cfg(target_arch = "aarch64")]
        let able = true;
        // Apart from functions, as Windows gets another description of frames.
        able.then(|| Native {
            memory: Rc::new(RefCell::new(CodeMemory::new(crate::machine::UNWIND_REGEXP))),
        })
    }
}

impl Compiler for Native {
    fn compile(&mut self, regex: &Regex, wide: bool) -> Option<Code> {
        if self.memory.borrow().is_refused() {
            return None;
        }
        let program = regex.program();
        if program.ops.len() > MAX_OPS || program.register_count > MAX_REGISTERS {
            return None;
        }
        // No flag brings this one about yet.
        let odd = |op: &Op| {
            matches!(
                op,
                Op::Assert(opon_regexp::native::Assertion::InputEndOrFinalNewline)
            )
        };
        if program.ops.iter().any(odd) {
            return None;
        }
        let (code, slack) = x64::compile(program, wide)?;
        if let Ok(path) = std::env::var("OPON_RE_DUMP") {
            let _ = std::fs::write(format!("{path}{}", u8::from(wide)), &code);
        }
        let block = CodeMemory::install(&self.memory, &code)?;
        // SAFETY: the code follows the convention of `MatchFn`.
        let run = unsafe { std::mem::transmute::<*mut u8, MatchFn>(block.ptr) };
        Some(Code {
            run,
            slack,
            size: code.len(),
            memory: Box::new(block),
        })
    }
}
