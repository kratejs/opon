//! Single executable applications: a program inside a copy of this
//! executable.
//!
//! Node's way works: `--experimental-sea-config FILE` writes a blob, and the
//! tool `postject` puts it into a copy of the executable, as a note called
//! `NODE_SEA_BLOB`, and flips the last character of [`FUSE`]. `--compile FILE
//! --out APP` does all of that at once; there the blob is at the end of the
//! file. What is in a blob is only for the same build to read.

use crate::support::{Binding, methods, push};
use opon_std::package::Json;
use opon_syntax::ast::SourceKind;
use opon_vm::{Result, Runtime, Value};
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::Path;
use std::sync::OnceLock;

/// `postject` looks for this text and turns the 0 into a 1. It may be in the
/// executable only once.
#[used]
static FUSE: [u8; 48] = *b"NODE_SEA_FUSE_fce680ab2cc467b6e072b8b5df1996b2:0";
const NOTE: &[u8] = b"NODE_SEA_BLOB\0";
/// Ends an executable with a program, after the blob and its length in eight
/// bytes.
const TRAILER: &[u8; 8] = b"oponsea1";
const MAGIC: &[u8; 8] = b"OPONBLOB";

/// How a program takes options for the runtime.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Extension {
    None,
    /// From `NODE_OPTIONS`.
    Env,
    /// From `--node-options=...` on its command line.
    Cli,
}

pub struct Program {
    pub code: String,
    pub is_module: bool,
    /// Whether to warn that this is experimental.
    warns: bool,
    pub exec_args: Vec<String>,
    pub extension: Extension,
    assets: Vec<(String, Vec<u8>)>,
}

/// Whether there is a program in this executable. Costs one read of memory.
pub fn is_sea() -> bool {
    // SAFETY: a valid place. Volatile, as the file is changed after the
    // compiler has seen what is there.
    let fuse = unsafe { std::ptr::read_volatile(&raw const FUSE[FUSE.len() - 1]) };
    fuse == b'1'
}

/// The program in this executable.
pub fn program() -> Option<&'static Program> {
    static PROGRAM: OnceLock<Option<Program>> = OnceLock::new();
    if !is_sea() {
        return None;
    }
    PROGRAM
        .get_or_init(|| Program::read(&find_blob()?))
        .as_ref()
}

// --- Finding the blob ----------------------------------------------------------------

fn find_blob() -> Option<Vec<u8>> {
    let file = std::fs::File::open("/proc/self/exe")
        .or_else(|_| std::fs::File::open(std::env::current_exe()?))
        .ok()?;
    let length = file.metadata().ok()?.len();
    let read = |at: u64, count: u64| -> Option<Vec<u8>> {
        // A wrong length must not ask for all memory.
        at.checked_add(count).filter(|&end| end <= length)?;
        let mut bytes = vec![0; usize::try_from(count).ok()?];
        file.read_exact_at(&mut bytes, at).ok()?;
        Some(bytes)
    };
    let end = read(length.checked_sub(16)?, 16)?;
    if end[8..] == TRAILER[..] {
        let count = u64::from_le_bytes(end[..8].try_into().ok()?);
        return read((length - 16).checked_sub(count)?, count);
    }
    // The notes of an ELF file of 64 bits.
    let head = read(0, 64)?;
    if head[..5] != *b"\x7fELF\x02" {
        return None;
    }
    let word = |bytes: &[u8], at: usize, size: usize| -> Option<u64> {
        let mut word = [0; 8];
        word[..size].copy_from_slice(bytes.get(at..at + size)?);
        Some(u64::from_le_bytes(word))
    };
    let (table, size, count) = (
        word(&head, 32, 8)?,
        word(&head, 54, 2)?,
        word(&head, 56, 2)?,
    );
    for i in 0..count {
        let entry = read(table.checked_add(i * size)?, size.max(56))?;
        const PT_NOTE: u64 = 4;
        if word(&entry, 0, 4)? != PT_NOTE {
            continue;
        }
        let notes = read(word(&entry, 8, 8)?, word(&entry, 32, 8)?)?;
        let mut at = 0;
        while let (Some(name), Some(size)) = (word(&notes, at, 4), word(&notes, at + 4, 4)) {
            let (name, size) = (name as usize, size as usize);
            let start = at + 12;
            let data = start.checked_add(name.next_multiple_of(4))?;
            if notes.get(start..start + name) == Some(NOTE) {
                return notes.get(data..data.checked_add(size)?).map(<[u8]>::to_vec);
            }
            at = data.checked_add(size.next_multiple_of(4))?;
        }
    }
    None
}

// --- The blob --------------------------------------------------------------------------

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }
    fn number(&mut self) -> Option<usize> {
        usize::try_from(u64::from_le_bytes(self.take(8)?.try_into().ok()?)).ok()
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let count = self.number()?;
        self.take(count)
    }
    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }
}

impl Program {
    fn read(blob: &[u8]) -> Option<Program> {
        let mut blob = Reader(blob.strip_prefix(MAGIC)?);
        let (is_module, warns) = (blob.number()? != 0, blob.number()? != 0);
        let extension = match blob.number()? {
            0 => Extension::None,
            1 => Extension::Env,
            _ => Extension::Cli,
        };
        let code = blob.text()?;
        let exec_args = (0..blob.number()?)
            .map(|_| blob.text())
            .collect::<Option<_>>()?;
        let assets = (0..blob.number()?)
            .map(|_| Some((blob.text()?, blob.bytes()?.to_vec())))
            .collect::<Option<_>>()?;
        Some(Program {
            code,
            is_module,
            warns,
            exec_args,
            extension,
            assets,
        })
    }
    fn write(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        let number = |out: &mut Vec<u8>, n: usize| out.extend((n as u64).to_le_bytes());
        let bytes = |out: &mut Vec<u8>, bytes: &[u8]| {
            out.extend((bytes.len() as u64).to_le_bytes());
            out.extend(bytes);
        };
        for n in [
            self.is_module as usize,
            self.warns as usize,
            self.extension as usize,
        ] {
            number(&mut out, n);
        }
        bytes(&mut out, self.code.as_bytes());
        number(&mut out, self.exec_args.len());
        self.exec_args
            .iter()
            .for_each(|arg| bytes(&mut out, arg.as_bytes()));
        number(&mut out, self.assets.len());
        for (name, data) in &self.assets {
            bytes(&mut out, name.as_bytes());
            bytes(&mut out, data);
        }
        out
    }
}

// --- Making them -------------------------------------------------------------------------

/// `--experimental-sea-config FILE`: writes a blob. Returns the exit code.
pub fn write_blob(config: &str) -> i32 {
    match blob_from(config) {
        Ok(output) => {
            println!("Wrote single executable preparation blob to {output}");
            0
        }
        Err(message) => {
            eprintln!("{message}");
            1
        }
    }
}

fn blob_from(config: &str) -> std::result::Result<String, String> {
    let text = std::fs::read_to_string(config)
        .map_err(|_| format!("Cannot read single executable configuration from {config}"))?;
    let json = Json::parse(&text).ok_or_else(|| {
        // The words of simdjson, by the likeliest reason.
        let is_open = !text.trim_end().ends_with(['}', ']']);
        let reason = if is_open {
            "INCOMPLETE_ARRAY_OR_OBJECT"
        } else {
            "TRAILING_CONTENT"
        };
        format!("Cannot parse JSON from {config}: {reason}")
    })?;
    let wrong = |field: &str, what: &str| format!("\"{field}\" field of {config} is not {what}");
    let text = |field: &str| {
        let text = json
            .get(field)
            .and_then(Json::as_str)
            .filter(|t| !t.is_empty());
        text.ok_or_else(|| wrong(field, "a non-empty string"))
    };
    let flag = |field: &str| match json.get(field) {
        None => Ok(false),
        Some(Json::Bool(value)) => Ok(*value),
        Some(_) => Err(wrong(field, "a Boolean")),
    };
    let (main, output) = (text("main")?, text("output")?);
    let is_quiet = flag("disableExperimentalSEAWarning")?;
    if flag("useSnapshot")? {
        return Err("\"useSnapshot\" is not supported: opon has no startup snapshots".into());
    }
    // Compiling again is all that a code cache would save.
    flag("useCodeCache")?;
    let is_module = match json.get("mainFormat") {
        None => false,
        Some(Json::String(format)) if format == "commonjs" => false,
        Some(Json::String(format)) if format == "module" => true,
        Some(_) => return Err(wrong("mainFormat", "one of \"commonjs\" or \"module\"")),
    };
    let mut exec_args = Vec::new();
    match json.get("execArgv") {
        None => {}
        Some(Json::Array(list)) => {
            for arg in list {
                exec_args.push(
                    arg.as_str()
                        .ok_or_else(|| wrong("execArgv", "an array of strings"))?
                        .to_string(),
                );
            }
        }
        Some(_) => return Err(wrong("execArgv", "an array of strings")),
    }
    let extension = match json.get("execArgvExtension").map(Json::as_str) {
        None => Extension::Env,
        Some(Some("none")) => Extension::None,
        Some(Some("env")) => Extension::Env,
        Some(Some("cli")) => Extension::Cli,
        Some(_) => {
            return Err(wrong(
                "execArgvExtension",
                "one of \"none\", \"env\", or \"cli\"",
            ));
        }
    };
    let mut assets = Vec::new();
    match json.get("assets") {
        None => {}
        Some(Json::Object(entries)) => {
            for (name, path) in entries {
                let path = path
                    .as_str()
                    .ok_or_else(|| wrong("assets", "a map of strings"))?;
                let data = std::fs::read(path).map_err(|_| format!("Cannot read asset {path}"))?;
                assets.push((name.clone(), data));
            }
        }
        Some(_) => return Err(wrong("assets", "a map of strings")),
    }
    let code = std::fs::read(main).map_err(|_| format!("Cannot read main script {main}"))?;
    let code = String::from_utf8_lossy(&code).into_owned();
    let program = Program {
        code,
        is_module,
        warns: !is_quiet,
        exec_args,
        extension,
        assets,
    };
    std::fs::write(output, program.write())
        .map_err(|_| format!("Cannot write output to {output}"))?;
    Ok(output.to_string())
}

/// `--compile FILE --out APP`: an executable with a program in it. `exec_args`
/// are the options given with it. Returns the exit code.
pub fn compile(file: &str, out: Option<&str>, exec_args: Vec<String>) -> i32 {
    match executable_from(file, out, exec_args) {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("{message}");
            1
        }
    }
}

fn executable_from(
    file: &str,
    out: Option<&str>,
    exec_args: Vec<String>,
) -> std::result::Result<(), String> {
    let path = std::fs::canonicalize(file).map_err(|e| format!("Cannot read {file}: {e}"))?;
    let code = std::fs::read(&path).map_err(|e| format!("Cannot read {file}: {e}"))?;
    let mut code = String::from_utf8_lossy(&code).into_owned();
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let is_module = match extension {
        "mjs" | "mts" => true,
        "cjs" | "cts" => false,
        _ => {
            crate::bindings::modules::may_be_module(&path.to_string_lossy())
                || crate::compile::needs_module(code.as_bytes(), false)
        }
    };
    if matches!(extension, "ts" | "mts" | "cts") {
        let kind = if is_module {
            SourceKind::Module
        } else {
            SourceKind::Script
        };
        let options = opon_syntax::ParseOptions {
            kind,
            ..Default::default()
        };
        let stripped = opon_syntax::strip_types(&code, &options);
        code = stripped.map_err(|e| format!("{file}: {}", e.message))?.code;
    }
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let out = out.map_or(stem, str::to_string);
    let mut exe = std::env::current_exe()
        .and_then(std::fs::read)
        .map_err(|e| format!("Cannot read the executable: {e}"))?;
    let fuse = &FUSE[..FUSE.len() - 1];
    let at = exe
        .windows(fuse.len())
        .position(|w| w == fuse)
        .ok_or("The executable has no place for a program")?;
    exe[at + fuse.len()] = b'1';
    let program = Program {
        code,
        is_module,
        warns: false,
        exec_args,
        extension: Extension::Env,
        assets: Vec::new(),
    };
    let blob = program.write();
    exe.extend(&blob);
    exe.extend((blob.len() as u64).to_le_bytes());
    exe.extend(TRAILER);
    write_executable(Path::new(&out), &exe).map_err(|e| format!("Cannot write {out}: {e}"))
}

/// Writes next to the place first: a program that runs cannot be written to,
/// and a failure leaves what was there.
fn write_executable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let new = path.with_file_name(name);
    let result = std::fs::write(&new, bytes)
        .and_then(|()| std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)))
        .and_then(|()| std::fs::rename(&new, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

// --- Running -------------------------------------------------------------------------------

/// Runs the program of this executable: `internal/main/embedding` returns
/// what runs it.
pub fn run(rt: &mut Runtime, program: &Program) -> Result {
    let entry = crate::builtins::run_script(rt, "internal/main/embedding")?;
    let Some(entry) = entry.as_object() else {
        return rt.throw_type("embedding returned nothing");
    };
    let run = rt.get(entry, opon_vm::PropertyKey::index(2))?;
    let modules = rt.string_value("modules");
    let internal_binding = crate::env::env(rt).internal_binding;
    let modules = rt.call(internal_binding, Value::UNDEFINED, &[modules])?;
    let formats = match modules.as_object() {
        Some(modules) => rt.get_str(modules, "moduleFormats")?,
        None => Value::UNDEFINED,
    };
    let format = match formats.as_object() {
        Some(formats) => rt.get_str(
            formats,
            if program.is_module {
                "kModule"
            } else {
                "kCommonJS"
            },
        )?,
        None => Value::UNDEFINED,
    };
    let code = rt.string_value(&program.code);
    rt.call(run, Value::UNDEFINED, &[code, format])
}

pub static BINDING: Binding = Binding {
    name: "sea",
    init: |rt, target| {
        methods(
            rt,
            target,
            &[
                ("isSea", |_, _| Ok(program().is_some().into())),
                ("isExperimentalSeaWarningNeeded", |_, _| {
                    Ok(program().is_some_and(|p| p.warns).into())
                }),
                ("getAsset", |rt, args| {
                    let name = crate::support::string_arg(rt, args, 0)?;
                    let asset = program().and_then(|p| p.assets.iter().find(|a| a.0 == name));
                    match asset {
                        Some((_, data)) => Ok(rt.new_array_buffer(data)?.into()),
                        None => Ok(Value::UNDEFINED),
                    }
                }),
                ("getAssetKeys", |rt, _| {
                    let list = rt.new_array();
                    for (name, _) in program().map_or(&[][..], |p| &p.assets) {
                        let name = rt.string_value(name);
                        push(rt, list, name);
                    }
                    Ok(list.into())
                }),
            ],
        );
        Ok(())
    },
};
