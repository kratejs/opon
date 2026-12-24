//! Executable memory, after Velo's `code_mem`: functions are packed into
//! chunks, and code is writable only while something is copied into it, and
//! not executable then.
//!
//! A system may refuse all this: macOS to a program with the hardened runtime
//! but without the entitlement `com.apple.security.cs.allow-jit`, Windows with
//! Arbitrary Code Guard, Linux with `PR_SET_MDWE` or by SELinux. `install`
//! then returns `None`, and does not ask again. What cannot be compiled stays in
//! the interpreter.

mod os;

use std::cell::RefCell;
use std::rc::Rc;

/// Address space asked for at once. macOS may give a program only one piece,
/// so there it has to be enough for all the code of a runtime. It takes
/// memory only where there is code.
const CHUNK: usize = if cfg!(target_os = "macos") {
    16 << 20
} else {
    1 << 20
};
const ALIGN: usize = 16;

struct Chunk {
    base: *mut u8,
    len: usize,
    top: usize,
    /// Up to here there is memory behind the addresses.
    ready: usize,
    /// How the system finds its way through the frames of code in here.
    _unwinding: Option<os::Unwinding>,
}
impl Drop for Chunk {
    fn drop(&mut self) {
        self._unwinding = None;
        // SAFETY: reserved by `CodeMemory::chunk`, and nothing in it is used
        // any more: see `CodeMemory::chunks`.
        unsafe { os::release(self.base, self.len) };
    }
}

pub struct CodeMemory {
    /// Every `Block` holds an `Rc` to this, so none is left when they go.
    chunks: Vec<Chunk>,
    /// Freed blocks: address and size.
    free: Vec<(*mut u8, usize)>,
    /// See `new`.
    unwind_info: &'static [u8],
    /// Bytes that chunks may still take.
    left: usize,
    /// The system did not give what was asked for.
    refused: bool,
}

/// Installed code. Its memory is reused once this is dropped.
pub struct Block {
    memory: Rc<RefCell<CodeMemory>>,
    pub ptr: *mut u8,
    size: usize,
}
impl Drop for Block {
    fn drop(&mut self) {
        self.memory.borrow_mut().free.push((self.ptr, self.size));
    }
}

impl CodeMemory {
    /// `unwind_info` is what Windows needs to know to get from any of the code
    /// to the Rust function that called it, in the system's format for the
    /// processor. It may be empty, and other systems do not look at it.
    pub fn new(unwind_info: &'static [u8]) -> CodeMemory {
        // For tests: 0 is a system that refuses.
        let left = std::env::var("OPON_JIT_MEMORY")
            .ok()
            .and_then(|v| v.parse().ok());
        CodeMemory {
            chunks: Vec::new(),
            free: Vec::new(),
            unwind_info,
            left: left.unwrap_or(usize::MAX),
            refused: false,
        }
    }

    /// Whether there is no use in making more code: the system does not give
    /// memory for it. A little may still fit where other code was.
    pub fn is_refused(&self) -> bool {
        self.refused
    }

    /// Copies code, which must work at any address, to where it can run.
    pub fn install(this: &Rc<RefCell<CodeMemory>>, code: &[u8]) -> Option<Block> {
        let size = code.len().next_multiple_of(ALIGN);
        let mut memory = this.borrow_mut();
        let fits = |b: &(*mut u8, usize)| b.1 >= size && b.1 <= size * 2;
        let (ptr, size) = match memory.free.iter().position(fits) {
            Some(i) => memory.free.swap_remove(i),
            None => (memory.bump(size)?, size),
        };
        // SAFETY: the block is inside a chunk, and unused.
        match unsafe { os::write(ptr, code) } {
            Ok(()) => Some(Block {
                memory: this.clone(),
                ptr,
                size,
            }),
            Err(os::Failure::Unchanged) => {
                memory.free.push((ptr, size));
                memory.refused = true;
                None
            }
            Err(os::Failure::NotExecutable) => {
                memory.refused = true;
                // If this is the first code, nothing is lost but the chunk.
                let chunk = memory.chunks.pop().expect("the block is in one");
                let is_only = chunk.top == memory.start() + size;
                if !memory.chunks.is_empty() || !is_only {
                    // Other code in the same pages can no longer run, and some
                    // of it is on the stack.
                    eprintln!("the system took back the right to run code that exists");
                    std::process::abort();
                }
                memory.free.clear();
                None
            }
        }
    }

    /// Where code starts in a chunk.
    fn start(&self) -> usize {
        match os::UNWINDS {
            true => self.unwind_info.len().next_multiple_of(ALIGN),
            false => 0,
        }
    }

    fn bump(&mut self, size: usize) -> Option<*mut u8> {
        if self.chunks.last().is_none_or(|c| c.len - c.top < size) {
            if self.refused {
                return None;
            }
            let chunk = self.chunk(size);
            self.refused = chunk.is_none();
            self.chunks.push(chunk?);
        }
        let chunk = self.chunks.last_mut()?;
        let end = chunk.top + size;
        if end > chunk.ready {
            let ready = end.next_multiple_of(os::STEP).min(chunk.len);
            // SAFETY: inside the chunk, and nothing was there before.
            let given = unsafe { os::commit(chunk.base.add(chunk.ready), ready - chunk.ready) };
            if !given {
                self.refused = true;
                return None;
            }
            chunk.ready = ready;
        }
        // SAFETY: inside the chunk.
        let ptr = unsafe { chunk.base.add(chunk.top) };
        chunk.top = end;
        Some(ptr)
    }

    /// A chunk with room for a block.
    fn chunk(&mut self, size: usize) -> Option<Chunk> {
        let start = self.start();
        let len = (start + size).next_multiple_of(CHUNK);
        self.left = self.left.checked_sub(len)?;
        let mut chunk = Chunk {
            base: os::reserve(len)?,
            len,
            top: start,
            ready: 0,
            _unwinding: None,
        };
        if start != 0 {
            // SAFETY: the start of a new chunk.
            unsafe {
                if !os::commit(chunk.base, os::STEP) {
                    return None;
                }
                chunk.ready = os::STEP;
                os::write(chunk.base, self.unwind_info).ok()?;
                chunk._unwinding = os::Unwinding::new(chunk.base, start, len);
            }
        }
        Some(chunk)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `return n`, on processors that there is a compiler for.
    fn returns(n: u8) -> Vec<u8> {
        if cfg!(target_arch = "x86_64") {
            vec![0xB8, n, 0, 0, 0, 0xC3] // mov eax, n; ret
        } else {
            let mov = 0x5280_0000 | (n as u32) << 5; // mov w0, n; ret
            [mov, 0xD65F_03C0]
                .iter()
                .flat_map(|w: &u32| w.to_le_bytes())
                .collect()
        }
    }
    fn call(block: &Block) -> u32 {
        // SAFETY: made of `returns`. Without arguments all conventions agree.
        unsafe { std::mem::transmute::<*mut u8, extern "C" fn() -> u32>(block.ptr)() }
    }
    fn memory() -> Rc<RefCell<CodeMemory>> {
        Rc::new(RefCell::new(CodeMemory::new(&[])))
    }

    #[test]
    fn runs_and_is_used_again() {
        let memory = memory();
        let install = |n| CodeMemory::install(&memory, &returns(n)).expect("allowed here");
        let mut blocks: Vec<Block> = (0..200).map(install).collect();
        for (n, block) in blocks.iter().enumerate() {
            assert_eq!(call(block), n as u32);
        }
        // New code at an address that has just run something else.
        for n in 0..200 {
            let old = blocks.swap_remove(n as usize % blocks.len());
            assert_eq!(call(&old), call(&old));
            let place = old.ptr;
            drop(old);
            let new = install(n);
            assert_eq!(new.ptr, place);
            assert_eq!(call(&new), n as u32);
            blocks.push(new);
        }
    }

    #[test]
    fn has_room_for_large_code() {
        let memory = memory();
        let small = CodeMemory::install(&memory, &returns(1)).expect("allowed here");
        let mut code = returns(2);
        code.resize(CHUNK + 5000, 0);
        let large = CodeMemory::install(&memory, &code).expect("allowed here");
        // And fills chunks up to the last byte.
        let half = |n| {
            let mut code = returns(n);
            code.resize(CHUNK / 2, 0);
            CodeMemory::install(&memory, &code).expect("allowed here")
        };
        let halves = [3, 4, 5].map(half);
        assert_eq!([&small, &large].map(call), [1, 2]);
        assert_eq!(halves.each_ref().map(call), [3, 4, 5]);
    }

    #[test]
    fn does_not_ask_twice() {
        let memory = memory();
        memory.borrow_mut().left = CHUNK;
        let first = CodeMemory::install(&memory, &returns(1)).expect("allowed here");
        let large = vec![0; CHUNK];
        assert!(CodeMemory::install(&memory, &large).is_none());
        assert!(memory.borrow().is_refused());
        assert_eq!(call(&first), 1);
        let place = first.ptr;
        drop(first);
        let again = CodeMemory::install(&memory, &returns(2)).expect("there is room");
        assert_eq!((again.ptr, call(&again)), (place, 2));
    }

    /// In a process of its own, as this cannot be undone.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_system_that_refuses() {
        const NAME: &str = "OPON_TEST_REFUSED";
        if std::env::var_os(NAME).is_none() {
            let test = std::env::current_exe().expect("it runs");
            let run = std::process::Command::new(test)
                .args(["--exact", "memory::tests::a_system_that_refuses"])
                .env(NAME, "1")
                .status();
            assert!(run.expect("starts").success());
            return;
        }
        const PR_SET_MDWE: i32 = 65;
        // SAFETY: a plain call. Memory cannot become executable from here on.
        if unsafe { libc::prctl(PR_SET_MDWE, 1usize, 0usize, 0usize, 0usize) } != 0 {
            eprintln!("this kernel cannot refuse");
            return;
        }
        let memory = memory();
        assert!(CodeMemory::install(&memory, &returns(1)).is_none());
        assert!(memory.borrow().is_refused());
        assert!(memory.borrow().chunks.is_empty());
        assert!(CodeMemory::install(&memory, &returns(1)).is_none());
    }
}
