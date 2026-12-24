//! The interactive session.

mod complete;
mod editor;
mod highlight;

use editor::{Editor, Event};
use opon_std::console::text_width;
use opon_std::host::{host, write_stdout};
use opon_std::inspect::{InspectOptions, allows_colors, inspect};
use opon_std::modules::os_module::{restore_terminal, set_raw, terminal_size};
use opon_std::{commonjs, event_loop, report, top_level_await};
use opon_syntax::ast::SourceKind;
use opon_syntax::names::Names;
use opon_syntax::{ParseOptions, parse_wtf8};
use opon_vm::code::Source;
use opon_vm::eval::ScriptOptions;
use opon_vm::shape::attr;
use opon_vm::{Result, Runtime, Value};
use std::path::PathBuf;

const NAME: &str = "REPL";
const PROMPT: &str = "> ";
const HISTORY: usize = 1000;

const HELP: &str = "\
.clear     Forget the text so far
.exit      Leave (as does Ctrl-D)
.help      Print this
.load F    Run the lines of file F
.save F    Write what was typed to file F
_          The last result
_error     The last exception
Tab completes names, Ctrl-R searches the history, Alt-Enter starts a new line.
";

pub fn run(rt: &mut Runtime) -> i32 {
    commonjs::define_globals(rt);
    for name in ["std", "os", "bjson"] {
        define_module(rt, name);
    }
    // SAFETY: plain numbers.
    let is_terminal = unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 };
    if is_terminal {
        run_terminal(rt)
    } else {
        run_lines(rt)
    }
    0
}

/// Makes a built-in module a global variable, unless the program has one of
/// that name.
fn define_module(rt: &mut Runtime, name: &str) {
    let global = rt.realm.global;
    let key = rt.key(name);
    if !rt.has_own_property(global, key).unwrap_or(true)
        && let Ok(Some((module, _))) = rt.import_now(&format!("qjs:{name}"))
        && let Ok(namespace) = rt.module_namespace(module)
    {
        rt.put_own(global, key, namespace.into(), attr::HIDDEN);
    }
}

/// Input that is no terminal: whole texts, without prompts.
fn run_lines(rt: &mut Runtime) {
    let mut session = Session::new(false);
    let mut text = String::new();
    let stdin = host(rt).stdin.clone();
    loop {
        let line = stdin.borrow_mut().read_line();
        let is_end = line.is_none();
        if let Some(line) = line {
            text.push_str(&String::from_utf8_lossy(&line));
            text.push('\n');
        }
        if !text.trim().is_empty() && (is_end || !is_unfinished(&text)) {
            if !session.handle(rt, text.trim_end()) {
                return;
            }
            text.clear();
        }
        if is_end {
            break;
        }
    }
    while event_loop::run_event_loop(rt).is_err() {
        report::report_exception(rt);
    }
}

fn run_terminal(rt: &mut Runtime) {
    let colors = allows_colors();
    let mut session = Session::new(colors);
    let mut editor = Editor::new(PROMPT, colors, read_history());
    let greeting = format!(
        "Opon v{}. Type .help for help.\n",
        env!("CARGO_PKG_VERSION")
    );
    write_stdout(rt, greeting.as_bytes());
    // Marks around pasted text.
    write_stdout(rt, b"\x1b[?2004h");
    loop {
        set_raw(0, false);
        editor.width = terminal_size(1).map_or(80, |s| s.0 as usize);
        let text = editor.draw();
        write_stdout(rt, text.as_bytes());
        host(rt).stdout.borrow_mut().flush();
        let erase = editor.erase();
        match event_loop::wait_for_input(rt, 0, |rt| write_stdout(rt, erase.as_bytes())) {
            Ok(event_loop::Woken::Input) => {}
            Ok(event_loop::Woken::Program) => {
                editor.forget_place();
                continue;
            }
            Err(_) => {
                editor.forget_place();
                session.show_error(rt);
                continue;
            }
        }
        let mut buffer = [0u8; 4096];
        // SAFETY: room for as many bytes.
        let count = unsafe { libc::read(0, buffer.as_mut_ptr().cast(), buffer.len()) };
        if count <= 0 {
            break;
        }
        editor.feed(&buffer[..count as usize]);
        let mut goes_on = true;
        while goes_on && let Some(event) = editor.next_event() {
            goes_on = handle_event(rt, &mut session, &mut editor, event);
        }
        if !goes_on {
            break;
        }
    }
    write_stdout(rt, b"\x1b[?2004l");
    host(rt).stdout.borrow_mut().flush();
    restore_terminal();
    write_history(editor.history());
}

/// Returns false to leave.
fn handle_event(
    rt: &mut Runtime,
    session: &mut Session,
    editor: &mut Editor,
    event: Event,
) -> bool {
    match event {
        Event::None => {}
        Event::End => {
            let text = editor.leave();
            write_stdout(rt, text.as_bytes());
            return false;
        }
        Event::Cancel => {
            let was_empty = editor.text().is_empty();
            let mut text = editor.leave();
            if was_empty {
                text += "(To exit, press Ctrl+D or type .exit)\r\n";
            }
            write_stdout(rt, text.as_bytes());
            editor.reset();
        }
        Event::Complete => {
            let before = editor.before_cursor();
            let line = before.rsplit('\n').next().unwrap_or("");
            if line.trim().is_empty() {
                editor.insert("  ");
                return true;
            }
            let (names, typed) = complete::complete(rt, &before);
            let common = complete::common_prefix(&names);
            if common.len() > typed {
                editor.insert(&common[typed..]);
            } else if names.len() > 1 {
                let text = editor.leave() + &columns(&names, editor.width);
                write_stdout(rt, text.as_bytes());
            }
        }
        Event::Submit => {
            let text = editor.text();
            if is_unfinished(&text) {
                editor.insert("\n");
                return true;
            }
            let shown = editor.leave();
            write_stdout(rt, shown.as_bytes());
            editor.remember(&text);
            editor.reset();
            if !text.trim().is_empty() {
                host(rt).stdout.borrow_mut().flush();
                // The program gets an ordinary terminal, and Ctrl-C a meaning.
                restore_terminal();
                return session.handle(rt, &text);
            }
        }
    }
    true
}

fn columns(names: &[String], width: usize) -> String {
    let column = names.iter().map(|n| text_width(n)).max().unwrap_or(0) + 2;
    let per_line = (width / column).max(1);
    let mut out = String::new();
    for line in names.chunks(per_line) {
        for name in line {
            out.push_str(name);
            out.push_str(&" ".repeat(column - text_width(name)));
        }
        out.truncate(out.trim_end().len());
        out.push_str("\r\n");
    }
    out
}

/// Whether a text is an error only because it ends too early.
fn is_unfinished(text: &str) -> bool {
    if text.trim_start().starts_with('.') {
        return false;
    }
    let parse = |text: &str| {
        let options = ParseOptions {
            kind: SourceKind::Script,
            ..ParseOptions::default()
        };
        parse_wtf8(text.as_bytes(), &mut Names::new(), &options)
    };
    let Err(error) = parse(text) else {
        return false;
    };
    if top_level_await::rewrite(text.as_bytes(), &ScriptOptions::default()).is_some()
        || parse(&format!("({text}\n)")).is_ok()
    {
        return false;
    }
    let end = text.trim_end().len() as u32;
    let is_open = [
        "Unterminated template",
        "Unterminated comment",
        "Unterminated multi",
    ]
    .iter()
    .any(|m| error.message.contains(m));
    is_open
        || error.message.contains("end of input")
        || error.span.start >= end && error.span.end >= end
}

struct Session {
    colors: bool,
    /// What was typed, for `.save`.
    lines: Vec<String>,
}

impl Session {
    fn new(colors: bool) -> Session {
        Session {
            colors,
            lines: Vec::new(),
        }
    }

    /// Runs a text or a command. Returns false to leave.
    fn handle(&mut self, rt: &mut Runtime, text: &str) -> bool {
        let trimmed = text.trim();
        if trimmed.starts_with('.') && !trimmed[1..].starts_with(|c: char| c.is_ascii_digit()) {
            return self.command(rt, trimmed);
        }
        self.lines.push(text.to_string());
        self.evaluate(rt, text);
        true
    }

    fn command(&mut self, rt: &mut Runtime, text: &str) -> bool {
        let (name, argument) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let argument = argument.trim();
        match name {
            ".exit" => return false,
            ".help" => write_stdout(rt, HELP.as_bytes()),
            ".clear" => {}
            ".save" => {
                let result = std::fs::write(argument, self.lines.join("\n") + "\n");
                let message = match result {
                    Ok(()) => format!("Session saved to: {argument}\n"),
                    Err(error) => format!("Failed to save: {error}\n"),
                };
                write_stdout(rt, message.as_bytes());
            }
            ".load" => match std::fs::read_to_string(argument) {
                Ok(text) => self.evaluate(rt, &text),
                Err(error) => write_stdout(rt, format!("Failed to load: {error}\n").as_bytes()),
            },
            _ => write_stdout(rt, b"Invalid REPL keyword\n"),
        }
        true
    }

    fn evaluate(&mut self, rt: &mut Runtime, text: &str) {
        let result = interruptibly(rt, |rt| evaluate(rt, text));
        match result {
            Ok(value) => {
                let global = rt.realm.global;
                rt.define_builtin(global, "_", value, attr::HIDDEN);
                let options = InspectOptions {
                    colors: self.colors,
                    ..Default::default()
                };
                let shown = inspect(rt, value, &options) + "\n";
                write_stdout(rt, shown.as_bytes());
            }
            Err(_) => self.show_error(rt),
        }
    }

    fn show_error(&mut self, rt: &mut Runtime) {
        let Some(error) = rt.catch_any() else { return };
        host(rt).unhandled_rejection = false;
        let global = rt.realm.global;
        rt.define_builtin(global, "_error", error, attr::HIDDEN);
        let options = InspectOptions {
            colors: self.colors,
            ..Default::default()
        };
        let text = inspect(rt, error, &options);
        let text = text
            .strip_prefix('[')
            .and_then(|t| t.strip_suffix(']'))
            .unwrap_or(&text);
        write_stdout(rt, format!("Uncaught {text}\n").as_bytes());
    }
}

/// Lets Ctrl-C stop the code and nothing else.
fn interruptibly(rt: &mut Runtime, f: impl FnOnce(&mut Runtime) -> Result) -> Result {
    use opon_std::event_loop::{is_pending, signal_arrived, take_pending};
    take_pending(libc::SIGINT);
    // SAFETY: the handler does only what one may do.
    let old = unsafe {
        libc::signal(
            libc::SIGINT,
            signal_arrived as *const () as libc::sighandler_t,
        )
    };
    let saved = rt
        .hooks
        .interrupt
        .replace(Box::new(|| is_pending(libc::SIGINT)));
    let result = f(rt);
    rt.hooks.interrupt = saved;
    // SAFETY: puts back what was there.
    unsafe { libc::signal(libc::SIGINT, old) };
    if result.is_err() && rt.is_uncatchable() && take_pending(libc::SIGINT) {
        rt.catch_any();
        let message = "Script execution was interrupted by `SIGINT`";
        return rt.throw_error(opon_vm::error::ErrorKind::Error, message);
    }
    result
}

fn evaluate(rt: &mut Runtime, text: &str) -> Result {
    let options = ScriptOptions::default();
    // `{ a: 1 }` is an object here, not a block.
    let trimmed = text.trim();
    if trimmed.starts_with('{') && !trimmed.ends_with(';') {
        let wrapped = Source::new(NAME, format!("({trimmed}\n)"));
        match rt.compile_script(&wrapped, &options) {
            Ok(code) => return rt.run_code(code, Value::NULL, rt.realm.global_this),
            Err(_) => {
                rt.catch_any();
            }
        }
    }
    let source = Source::new(NAME, text);
    if !top_level_await::needs_rewrite(text.as_bytes(), &options) {
        let value = rt.eval_script(&source, &options)?;
        event_loop::run_microtasks(rt)?;
        return Ok(value);
    }
    let promise = top_level_await::eval_async(rt, &source, &options)?;
    let promise = promise.as_object().expect("a promise");
    match event_loop::wait_for(rt, promise)?.and_then(|v| v.as_object()) {
        Some(result) => rt.get_str(result, "value"),
        None => Ok(Value::UNDEFINED),
    }
}

/// `OPON_REPL_HISTORY` names another file, or none if it is empty.
fn history_file() -> Option<PathBuf> {
    match std::env::var_os("OPON_REPL_HISTORY") {
        Some(path) if path.is_empty() => None,
        Some(path) => Some(path.into()),
        None => Some(PathBuf::from(std::env::var_os("HOME")?).join(".opon_repl_history")),
    }
}

/// One entry per line; line breaks inside are written as `\n`.
fn read_history() -> Vec<String> {
    let text = history_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    let unescape = |line: &str| {
        let mut out = String::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => out.push(if chars.next() == Some('n') {
                    '\n'
                } else {
                    '\\'
                }),
                c => out.push(c),
            }
        }
        out
    };
    text.lines().map(unescape).collect()
}

fn write_history(entries: &[String]) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let Some(path) = history_file() else { return };
    let start = entries.len().saturating_sub(HISTORY);
    let lines: Vec<String> = entries[start..]
        .iter()
        .map(|e| e.replace('\\', "\\\\").replace('\n', "\\n"))
        .collect();
    // It may hold secrets: nobody else may read it.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path);
    if let Ok(mut file) = file {
        let _ = file.write_all((lines.join("\n") + "\n").as_bytes());
    }
}
