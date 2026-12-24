//! What a program prints when an exception ends it: as Node, the source line,
//! a mark under the place, and the stack.

use crate::host::{host, write_stderr};
use crate::inspect::{self, InspectOptions};
use opon_vm::error::ErrorData;
use opon_vm::object::Object;
use opon_vm::{Runtime, Value};

/// A place in a file: name, line and column from one, and the line's text.
struct Place {
    name: String,
    line: u32,
    column: u32,
    text: Option<String>,
}

/// Prints the exception that was just thrown, and clears it.
pub fn report_exception(rt: &mut Runtime) {
    let Some(error) = rt.catch_any() else { return };
    let is_rejection = std::mem::take(&mut host(rt).unhandled_rejection);
    let text = rt.enter(|rt| describe(rt, error, is_rejection));
    write_stderr(rt, text.as_bytes());
}

fn describe(rt: &mut Runtime, error: Value, is_rejection: bool) -> String {
    let object = error
        .as_object()
        .filter(|o| o.data::<ErrorData>().is_some());
    let mut out = String::new();
    // Found before the stack is turned into text, which forgets the code.
    if let Some(place) = object.and_then(|o| place_of(rt, o)) {
        out.push_str(&format!("{}:{}\n", place.name, place.line));
        if let Some(text) = &place.text {
            out.push_str(&excerpt(text, place.column as usize));
        }
        out.push('\n');
    } else {
        out.push_str("Uncaught:\n");
    }
    let colors = host(rt).stderr.borrow_mut().is_terminal();
    let options = InspectOptions {
        colors: colors && inspect::allows_colors(),
        ..Default::default()
    };
    if object.is_none() && is_rejection {
        let text = inspect::inspect(rt, error, &options);
        out.push_str(&format!(
            "[UnhandledPromiseRejection: This error originated either by throwing inside of an async function without a catch block, or by rejecting a promise which was not handled with .catch(). The promise rejected with the reason \"{text}\".] {{\n  code: 'ERR_UNHANDLED_REJECTION'\n}}\n"
        ));
    } else {
        out.push_str(&inspect::inspect(rt, error, &options));
        out.push('\n');
    }
    out.push_str(&format!("\nOpon v{}\n", env!("CARGO_PKG_VERSION")));
    out
}

fn place_of(rt: &mut Runtime, error: Object) -> Option<Place> {
    let data = error.data::<ErrorData>()?;
    if data.position.is_none()
        && let Some(frame) = data.frames.first()
    {
        let source = &frame.code.unit.source;
        let (line, column) = frame.code.position(frame.pc as usize);
        let text = source
            .line(line)
            .map(|t| String::from_utf8_lossy(t).into_owned());
        return Some(Place {
            name: source.name.clone(),
            line,
            column,
            text,
        });
    }
    // Else from the text: `name:line:column` of a syntax error or of the first
    // call.
    let stack = rt.error_stack(error).as_string()?.to_rust_string();
    let first = stack
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("at "))?;
    let place = match first.strip_suffix(')') {
        Some(call) => call.rsplit_once(" (")?.1,
        None => first,
    };
    let (rest, column) = place.rsplit_once(':')?;
    let (name, line) = rest.rsplit_once(':')?;
    let (line, column) = (line.parse().ok()?, column.parse().ok()?);
    let text = std::fs::read_to_string(name).ok();
    let known = host(rt).sources.get(name).cloned();
    let text = known.or(text)?;
    let text = text.lines().nth(line as usize - 1).map(str::to_string);
    Some(Place {
        name: name.to_string(),
        line,
        column,
        text,
    })
}

/// The line and a caret. Long lines are cut around the place.
fn excerpt(line: &str, column: usize) -> String {
    const WIDTH: usize = 120;
    let units: Vec<char> = line.chars().collect();
    // Columns count UTF-16 units.
    let mut at = 0;
    let mut left = column.saturating_sub(1);
    while at < units.len() && left > 0 {
        left = left.saturating_sub(units[at].len_utf16());
        at += 1;
    }
    let start = if units.len() > WIDTH {
        at.saturating_sub(WIDTH / 2)
    } else {
        0
    };
    let shown: String = units[start..].iter().take(WIDTH).collect();
    // Tabs stay tabs, so that the caret is below its character.
    let indent: String = units[start..at]
        .iter()
        .map(|&c| if c == '\t' { '\t' } else { ' ' })
        .collect();
    format!("{shown}\n{indent}^\n")
}
