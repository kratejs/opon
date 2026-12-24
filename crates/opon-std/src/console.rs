//! `console` and `print`.

use crate::host::{host, write_stderr, write_stdout};
use crate::inspect::{self, InspectOptions, format, inspect, read_options};
use opon_vm::convert::to_boolean;
use opon_vm::object::Object;
use opon_vm::shape::attr;
use opon_vm::{Args, Result, Runtime, Value};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::time::Instant;

/// What `console` remembers between calls.
#[derive(Default)]
pub struct State {
    indent: usize,
    counts: HashMap<String, u64>,
    timers: HashMap<String, Instant>,
    /// Whether standard output and error show colours, once known.
    colors: [Option<bool>; 2],
}

const OUT: i32 = 0;
const ERR: i32 = 1;

pub fn new_console(rt: &mut Runtime) -> Value {
    let console = rt.new_object();
    for (name, stream) in [
        ("log", OUT),
        ("info", OUT),
        ("debug", OUT),
        ("warn", ERR),
        ("error", ERR),
    ] {
        define(rt, console, name, log, stream);
    }
    for (name, f) in [
        ("trace", trace as opon_vm::function::NativeFn),
        ("dir", dir),
        ("dirxml", |rt, args| print_values(rt, OUT, args.list)),
        ("assert", assert),
        ("count", count),
        ("countReset", count_reset),
        ("group", group),
        ("groupCollapsed", group),
        ("groupEnd", group_end),
        ("time", time),
        ("timeEnd", |rt, args| time_log(rt, args, true)),
        ("timeLog", |rt, args| time_log(rt, args, false)),
        ("table", table),
        ("clear", clear),
    ] {
        define(rt, console, name, f, 0);
    }
    rt.define_tag(console, "console");
    console.into()
}

/// The methods can be enumerated, as the web's.
fn define(
    rt: &mut Runtime,
    console: Object,
    name: &str,
    f: opon_vm::function::NativeFn,
    magic: i32,
) {
    let key = rt.key(name);
    let f = rt.new_native_function(key, 0, f, magic);
    rt.put_own(console, key, f.into(), attr::ALL);
}

/// How values are shown on a stream.
fn options(rt: &Runtime, stream: i32) -> InspectOptions {
    let mut host = host(rt);
    let colors = match host.console.colors[stream as usize] {
        Some(colors) => colors,
        None => {
            let file = if stream == OUT {
                &host.stdout
            } else {
                &host.stderr
            };
            let forced = std::env::var_os("FORCE_COLOR").is_some_and(|v| !v.is_empty() && v != "0");
            let colors = forced || file.borrow_mut().is_terminal() && inspect::allows_colors();
            host.console.colors[stream as usize] = Some(colors);
            colors
        }
    };
    InspectOptions {
        colors,
        ..InspectOptions::default()
    }
}

fn write_line(rt: &Runtime, stream: i32, mut text: String) {
    let indent = host(rt).console.indent;
    if indent > 0 {
        let spaces = " ".repeat(indent);
        text = spaces.clone() + &text.replace('\n', &format!("\n{spaces}"));
    }
    text.push('\n');
    if stream == OUT {
        write_stdout(rt, text.as_bytes())
    } else {
        write_stderr(rt, text.as_bytes())
    }
}

fn print_values(rt: &mut Runtime, stream: i32, values: &[Value]) -> Result {
    let options = options(rt, stream);
    let text = format(rt, values, &options)?;
    write_line(rt, stream, text);
    Ok(Value::UNDEFINED)
}

fn log(rt: &mut Runtime, args: &Args) -> Result {
    print_values(rt, args.magic(), args.list)
}

/// `print`: each value converted to a string, as quickjs-ng does it.
pub fn print(rt: &mut Runtime, args: &Args) -> Result {
    let mut line = Vec::new();
    for (i, &value) in args.list.iter().enumerate() {
        if i > 0 {
            line.push(b' ');
        }
        let text = crate::host::to_bytes(rt, value);
        match rt.catch(text)? {
            Ok(text) => line.extend_from_slice(&text),
            Err(_) => line.extend_from_slice(b"<exception>"),
        }
    }
    line.push(b'\n');
    write_stdout(rt, &line);
    Ok(Value::UNDEFINED)
}

fn trace(rt: &mut Runtime, args: &Args) -> Result {
    let options = options(rt, ERR);
    let message = format(rt, args.list, &options)?;
    let mut text = String::from("Trace");
    if !message.is_empty() {
        text += &format!(": {message}");
    }
    let frames = rt.stack_frames(None);
    let holder = rt.new_object_with_proto(None);
    let stack = rt.stack_text(holder, None, &frames);
    if let Some(at) = stack.find("\n    at") {
        text += &stack[at..];
    }
    write_line(rt, ERR, text);
    Ok(Value::UNDEFINED)
}

fn dir(rt: &mut Runtime, args: &Args) -> Result {
    let defaults = InspectOptions {
        custom: false,
        ..options(rt, OUT)
    };
    let options = read_options(rt, args.get(1), defaults)?;
    let text = inspect(rt, args.get(0), &options);
    write_line(rt, OUT, text);
    Ok(Value::UNDEFINED)
}

fn assert(rt: &mut Runtime, args: &Args) -> Result {
    if to_boolean(args.get(0)) {
        return Ok(Value::UNDEFINED);
    }
    let rest = args.list.get(1..).unwrap_or_default();
    match rest.first() {
        Some(first) if first.is_string() => {
            let text = first.as_string().expect("just checked").to_rust_string();
            let mut values = opon_vm::List::from_slice(rt, rest);
            values[0] = rt.string_value(&format!("Assertion failed: {text}"));
            print_values(rt, ERR, &values)
        }
        Some(_) => {
            let mut values = opon_vm::List::new(rt);
            let text = rt.string_value("Assertion failed:");
            values.push(rt, text);
            rest.iter().for_each(|&v| values.push(rt, v));
            print_values(rt, ERR, &values)
        }
        None => {
            write_line(rt, ERR, "Assertion failed".into());
            Ok(Value::UNDEFINED)
        }
    }
}

fn label(rt: &mut Runtime, args: &Args) -> Result<String> {
    match args.get(0) {
        Value::UNDEFINED => Ok("default".into()),
        value => Ok(rt.to_string(value)?.to_rust_string()),
    }
}

fn count(rt: &mut Runtime, args: &Args) -> Result {
    let label = label(rt, args)?;
    let mut host = host(rt);
    let count = host.console.counts.entry(label.clone()).or_insert(0);
    *count += 1;
    let text = format!("{label}: {count}");
    write_line(rt, OUT, text);
    Ok(Value::UNDEFINED)
}
fn count_reset(rt: &mut Runtime, args: &Args) -> Result {
    let label = label(rt, args)?;
    if host(rt).console.counts.remove(&label).is_none() {
        write_line(
            rt,
            ERR,
            format!("Warning: Count for '{label}' does not exist"),
        );
    }
    Ok(Value::UNDEFINED)
}

fn group(rt: &mut Runtime, args: &Args) -> Result {
    if !args.is_empty() {
        print_values(rt, OUT, args.list)?;
    }
    host(rt).console.indent += 2;
    Ok(Value::UNDEFINED)
}
fn group_end(rt: &mut Runtime, _: &Args) -> Result {
    let mut host = host(rt);
    host.console.indent = host.console.indent.saturating_sub(2);
    Ok(Value::UNDEFINED)
}

fn time(rt: &mut Runtime, args: &Args) -> Result {
    let label = label(rt, args)?;
    let warning = format!("Warning: Label '{label}' already exists for console.time()");
    match host(rt).console.timers.entry(label) {
        Entry::Vacant(entry) => {
            entry.insert(Instant::now());
        }
        Entry::Occupied(_) => write_line(rt, ERR, warning),
    }
    Ok(Value::UNDEFINED)
}

fn time_log(rt: &mut Runtime, args: &Args, is_end: bool) -> Result {
    let label = label(rt, args)?;
    let start = match is_end {
        true => host(rt).console.timers.remove(&label),
        false => host(rt).console.timers.get(&label).copied(),
    };
    let Some(start) = start else {
        let name = if is_end { "timeEnd" } else { "timeLog" };
        write_line(
            rt,
            ERR,
            format!("Warning: No such label '{label}' for console.{name}()"),
        );
        return Ok(Value::UNDEFINED);
    };
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let mut text = format!("{label}: {}", duration_text(ms));
    if !is_end && args.len() > 1 {
        let options = options(rt, OUT);
        text = text + " " + &format(rt, &args.list[1..], &options)?;
    }
    write_line(rt, OUT, text);
    Ok(Value::UNDEFINED)
}

fn duration_text(ms: f64) -> String {
    let seconds = ms / 1000.0;
    if seconds >= 3600.0 {
        let minutes = seconds / 60.0;
        return format!(
            "{}:{:02} (h:mm)",
            (minutes / 60.0) as u64,
            minutes as u64 % 60
        );
    }
    if seconds >= 60.0 {
        return format!(
            "{}:{:06.3} (m:ss.mmm)",
            (seconds / 60.0) as u64,
            seconds % 60.0
        );
    }
    if seconds >= 1.0 {
        return format!("{seconds:.3}s");
    }
    let text = format!("{ms:.3}");
    format!("{}ms", text.trim_end_matches('0').trim_end_matches('.'))
}

fn clear(rt: &mut Runtime, _: &Args) -> Result {
    if host(rt).stdout.borrow_mut().is_terminal() {
        write_stdout(rt, b"\x1b[1;1H\x1b[0J");
    }
    Ok(Value::UNDEFINED)
}

// --- console.table ----------------------------------------------------------------

fn table(rt: &mut Runtime, args: &Args) -> Result {
    let Some(data) = args.get(0).as_object() else {
        return print_values(rt, OUT, args.list);
    };
    let options = InspectOptions {
        depth: 0,
        ..options(rt, OUT)
    };
    let wanted = match args.get(1) {
        Value::UNDEFINED => None,
        list => {
            let mut names = Vec::new();
            for &name in rt.iterate_to_list(list)?.iter() {
                names.push(rt.to_string(name)?.to_rust_string());
            }
            Some(names)
        }
    };
    let mut rows: Vec<(String, Value)> = Vec::new();
    // The collector must see what `rows` holds.
    let mut held = opon_vm::List::new(rt);
    let mut index_name = "(index)";
    if let Some(contents) = opon_vm::builtins::collections::contents(rt, data) {
        index_name = "(iteration index)";
        let is_map = data.kind() == opon_vm::cell::Kind::Map;
        if is_map {
            let lines = contents
                .chunks(2)
                .enumerate()
                .map(|(i, e)| {
                    vec![
                        i.to_string(),
                        inspect(rt, e[0], &options),
                        inspect(rt, e[1], &options),
                    ]
                })
                .collect();
            let head = [index_name, "Key", "Values"].map(String::from).to_vec();
            write_line(rt, OUT, draw_table(&head, lines));
            return Ok(Value::UNDEFINED);
        }
        for (i, &value) in contents.iter().enumerate() {
            held.push(rt, value);
            rows.push((i.to_string(), value));
        }
    } else {
        for &name in rt.enumerable_own_names(data)?.iter() {
            let key = rt.to_property_key(name)?;
            let value = rt.get(data, key)?;
            held.push(rt, value);
            rows.push((rt.to_string(name)?.to_rust_string(), value));
        }
    }
    let mut columns: Vec<String> = wanted.clone().unwrap_or_default();
    let mut has_values = false;
    let mut cells = Vec::new();
    for (index, value) in rows {
        let mut row: HashMap<String, String> = HashMap::new();
        let mut plain = String::new();
        match value.as_object().filter(|o| !o.is_callable()) {
            Some(o) => {
                for &name in rt.enumerable_own_names(o)?.iter() {
                    let text = rt.to_string(name)?.to_rust_string();
                    if wanted.as_ref().is_some_and(|w| !w.contains(&text)) {
                        continue;
                    }
                    let key = rt.to_property_key(name)?;
                    let cell = rt.get(o, key)?;
                    if !columns.contains(&text) {
                        columns.push(text.clone());
                    }
                    row.insert(text, inspect(rt, cell, &options));
                }
            }
            None => {
                has_values = wanted.is_none();
                plain = inspect(rt, value, &options);
            }
        }
        cells.push((index, row, plain));
    }
    let mut head = vec![index_name.to_string()];
    head.extend(columns.iter().cloned());
    if has_values {
        head.push("Values".into());
    }
    let lines = cells
        .into_iter()
        .map(|(index, mut row, plain)| {
            let mut line = vec![index];
            line.extend(columns.iter().map(|c| row.remove(c).unwrap_or_default()));
            if has_values {
                line.push(plain);
            }
            line
        })
        .collect();
    write_line(rt, OUT, draw_table(&head, lines));
    Ok(Value::UNDEFINED)
}

/// Columns that a character takes on a terminal: two for wide ones.
pub fn char_width(c: char) -> usize {
    let c = c as u32;
    let is_wide = matches!(c,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE6F | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6 | 0x1F300..=0x1F64F | 0x1F900..=0x1F9FF | 0x20000..=0x3FFFD);
    let is_mark =
        matches!(c, 0..0x20 | 0x7F..0xA0 | 0x300..=0x36F | 0x200B..=0x200F | 0xFE00..=0xFE0F);
    if is_mark { 0 } else { 1 + is_wide as usize }
}

/// Columns that text takes, without colours.
pub fn text_width(text: &str) -> usize {
    let mut width = 0;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            chars.by_ref().take_while(|&c| c != 'm').for_each(drop);
        } else {
            width += char_width(c);
        }
    }
    width
}

fn draw_table(head: &[String], rows: Vec<Vec<String>>) -> String {
    let widths: Vec<usize> = (0..head.len())
        .map(|c| {
            rows.iter()
                .map(|r| &r[c])
                .chain([&head[c]])
                .map(|t| text_width(t))
                .max()
                .unwrap_or(0)
                + 2
        })
        .collect();
    let rule = |left: &str, middle: &str, right: &str| {
        let parts: Vec<String> = widths.iter().map(|&w| "─".repeat(w)).collect();
        format!("{left}{}{right}", parts.join(middle))
    };
    let line = |cells: &[String]| {
        let parts: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(text, &width)| format!(" {text}{}", " ".repeat(width - 1 - text_width(text))))
            .collect();
        format!("│{}│", parts.join("│"))
    };
    let mut out = vec![rule("┌", "┬", "┐"), line(head), rule("├", "┼", "┤")];
    out.extend(rows.iter().map(|r| line(r)));
    out.push(rule("└", "┴", "┘"));
    out.join("\n")
}
