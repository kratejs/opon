//! `--compile`: bytecode, alone or behind a copy of this executable.
//!
//! An executable with a program ends in the bytecode, `MAGIC`, and the length
//! of the bytecode in four bytes.

use crate::args::{Compile, Options, fail};
use crate::run::{detect_goal, read_program};
use opon_bytecode::serialize;
use opon_std::module_loader;
use opon_vm::code::Source;
use opon_vm::{Result, Runtime};
use std::io::{Read, Seek, SeekFrom};

const MAGIC: &[u8; 8] = b"oponexe1";
const TRAILER: usize = MAGIC.len() + 4;

/// The program inside this executable, if it has one.
pub fn embedded_program() -> Option<Vec<u8>> {
    let mut exe = open_self()?;
    let end = exe.seek(SeekFrom::End(-(TRAILER as i64))).ok()?;
    let mut trailer = [0; TRAILER];
    exe.read_exact(&mut trailer).ok()?;
    let length = trailer.strip_prefix(MAGIC)?;
    let length = u32::from_le_bytes(length.try_into().ok()?);
    exe.seek(SeekFrom::Start(end.checked_sub(length as u64)?))
        .ok()?;
    let mut program = vec![0; length as usize];
    exe.read_exact(&mut program).ok()?;
    Some(program)
}

fn open_self() -> Option<std::fs::File> {
    #[cfg(target_os = "linux")]
    return std::fs::File::open("/proc/self/exe").ok();
    #[cfg(not(target_os = "linux"))]
    return std::fs::File::open(std::env::current_exe().ok()?).ok();
}

/// Whether a file is what `--bytecode` writes.
pub fn is_bytecode(bytes: &[u8]) -> bool {
    opon_std::script::is_compiled(bytes)
}

pub fn compile(rt: &mut Runtime, compile: &Compile, options: &Options) -> Result<()> {
    let (path, text) = read_program(&compile.file);
    let goal = detect_goal(rt, &path, &text, options.goal)?;
    let script_options = module_loader::options_for(rt, &path);
    let text = module_loader::to_source(text);
    // The name is all that is left of the place: keep it short and free of
    // the directories of whoever compiles.
    let name = std::path::Path::new(&path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let settings = serialize::Options {
        strip_source: options.strip > 0,
        strip_positions: options.strip > 1,
    };
    let code = if goal == crate::args::Goal::Module {
        let source = Source::new(name, text);
        let module = rt.compile_module(&source, &script_options)?;
        let (unit, source) = module.compiled().expect("made from text");
        serialize::write(unit, &source.name, &source.text, &settings)
    } else {
        let source = Source::new(name, text);
        let code = rt.enter(|rt| rt.compile_script(&source, &script_options))?;
        serialize::write(&code.unit.unit, &source.name, &source.text, &settings)
    };
    let mut out = Vec::new();
    if !compile.bytecode {
        let exe = match &compile.exe {
            Some(exe) => std::fs::read(exe),
            None => std::env::current_exe().and_then(std::fs::read),
        };
        out = exe.unwrap_or_else(|e| fail(&format!("cannot read the executable: {e}")));
        // It may have a program already.
        if let Some(at) = out.len().checked_sub(TRAILER)
            && let Some(length) = out[at..].strip_prefix(MAGIC)
        {
            let length = u32::from_le_bytes(length.try_into().expect("four bytes"));
            out.truncate(at.saturating_sub(length as usize));
        }
    }
    let length = u32::try_from(code.len()).unwrap_or_else(|_| fail("the program is too long"));
    out.extend_from_slice(&code);
    if !compile.bytecode {
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&length.to_le_bytes());
    }
    if let Err(error) = write(&compile.out, &out, !compile.bytecode) {
        fail(&format!("cannot write '{}': {error}", compile.out));
    }
    Ok(())
}

fn write(path: &str, bytes: &[u8], is_executable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // A running program cannot be written to, but its name can be used again.
    if is_executable {
        let _ = std::fs::remove_file(path);
    }
    std::fs::write(path, bytes)?;
    if is_executable {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}
