//! Colours for source text as it is typed: a rough scanner that never fails.

const KEYWORDS: [&str; 47] = [
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "finally",
    "for",
    "from",
    "function",
    "get",
    "if",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "of",
    "return",
    "set",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "try",
    "type",
    "typeof",
    "using",
    "var",
    "void",
    "while",
    "with",
    "yield",
    "satisfies",
];
const LITERALS: [&str; 6] = ["true", "false", "null", "undefined", "NaN", "Infinity"];

pub fn keywords() -> impl Iterator<Item = &'static str> {
    KEYWORDS.into_iter().chain(LITERALS)
}

const KEYWORD: &str = "35";
const LITERAL: &str = "33";
const STRING: &str = "32";
const COMMENT: &str = "90";
const REGEXP: &str = "31";
const CALL: &str = "34";

/// The colour of each character; empty for none.
pub fn styles(text: &[char]) -> Vec<&'static str> {
    let mut out = vec![""; text.len()];
    let mut at = 0;
    // Whether a slash here divides, rather than begins a pattern.
    let mut after_value = false;
    // For templates: braces open since `${`.
    let mut templates: Vec<usize> = Vec::new();
    while at < text.len() {
        let start = at;
        let c = text[at];
        let next = text.get(at + 1).copied().unwrap_or('\0');
        let style = match c {
            '/' if next == '/' => {
                at = find(text, at, |c| c == '\n');
                COMMENT
            }
            '/' if next == '*' => {
                at += 2;
                while at < text.len() && !(text[at] == '*' && text.get(at + 1) == Some(&'/')) {
                    at += 1;
                }
                at = (at + 2).min(text.len());
                COMMENT
            }
            '"' | '\'' => {
                at = quoted(text, at + 1, c);
                after_value = true;
                STRING
            }
            '`' => {
                at = template(text, at + 1, &mut templates);
                after_value = true;
                STRING
            }
            '}' if templates.last() == Some(&0) => {
                templates.pop();
                at = template(text, at + 1, &mut templates);
                after_value = true;
                STRING
            }
            '/' if !after_value => {
                at = pattern(text, at + 1);
                after_value = true;
                REGEXP
            }
            c if c.is_ascii_digit() || c == '.' && next.is_ascii_digit() => {
                at = find(text, at, |c| {
                    !(c.is_ascii_alphanumeric() || c == '.' || c == '_')
                });
                after_value = true;
                LITERAL
            }
            c if is_word(c) => {
                at = find(text, at, |c| !is_word(c));
                let word: String = text[start..at].iter().collect();
                let after_dot = start > 0 && text[start - 1] == '.';
                after_value = true;
                if after_dot {
                    ""
                } else if LITERALS.contains(&&*word) {
                    LITERAL
                } else if KEYWORDS.contains(&&*word) {
                    after_value = matches!(&*word, "this" | "super");
                    KEYWORD
                } else if text.get(at) == Some(&'(') {
                    CALL
                } else {
                    ""
                }
            }
            _ => {
                at += 1;
                match (c, templates.last_mut()) {
                    ('{', Some(open)) => *open += 1,
                    ('}', Some(open)) => *open -= 1,
                    _ => {}
                }
                if !c.is_whitespace() {
                    after_value = matches!(c, ')' | ']' | '}');
                }
                ""
            }
        };
        out[start..at].fill(style);
    }
    out
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '#')
}

fn find(text: &[char], from: usize, stop: impl Fn(char) -> bool) -> usize {
    text[from..]
        .iter()
        .position(|&c| stop(c))
        .map_or(text.len(), |n| from + n)
}

/// Past the closing quote, or the end of the line.
fn quoted(text: &[char], mut at: usize, quote: char) -> usize {
    while at < text.len() && text[at] != '\n' {
        match text[at] {
            '\\' => at += 1,
            c if c == quote => return at + 1,
            _ => {}
        }
        at += 1;
    }
    at.min(text.len())
}

/// Past the closing quote, or `${`.
fn template(text: &[char], mut at: usize, open: &mut Vec<usize>) -> usize {
    while at < text.len() {
        match text[at] {
            '\\' => at += 1,
            '`' => return at + 1,
            '$' if text.get(at + 1) == Some(&'{') => {
                open.push(0);
                return at + 2;
            }
            _ => {}
        }
        at += 1;
    }
    text.len()
}

fn pattern(text: &[char], mut at: usize) -> usize {
    let mut in_class = false;
    while at < text.len() && text[at] != '\n' {
        match text[at] {
            '\\' => at += 1,
            '[' => in_class = true,
            ']' => in_class = false,
            '/' if !in_class => return find(text, at + 1, |c| !c.is_ascii_alphabetic()),
            _ => {}
        }
        at += 1;
    }
    at.min(text.len())
}

/// For a cursor on or behind a bracket: where its partner is.
pub fn matching_bracket(text: &[char], cursor: usize) -> Option<usize> {
    let at = [cursor.checked_sub(1), Some(cursor)]
        .into_iter()
        .flatten()
        .find(|&i| text.get(i).is_some_and(|c| "()[]{}".contains(*c)))?;
    let styles = styles(text);
    let is_code = |i: usize| !matches!(styles[i], STRING | COMMENT | REGEXP);
    if !is_code(at) {
        return None;
    }
    let forwards = "([{".contains(text[at]);
    let mut depth = 0;
    let mut i = at;
    loop {
        if is_code(i) {
            match text[i] {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ => {}
            }
        }
        if depth == 0 {
            return Some(i);
        }
        i = if forwards { i + 1 } else { i.checked_sub(1)? };
        if i >= text.len() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        styles(&chars)
            .iter()
            .map(|s| match *s {
                KEYWORD => 'k',
                LITERAL => 'n',
                STRING => 's',
                COMMENT => 'c',
                REGEXP => 'r',
                CALL => 'f',
                _ => '.',
            })
            .collect()
    }

    #[test]
    fn scans() {
        assert_eq!(shown("let a=1//x"), "kkk...nccc");
        assert_eq!(shown("f('a') / 2"), "f.sss....n");
        assert_eq!(shown("x = /[/]a/g"), "....rrrrrrr");
        assert_eq!(shown("`a${b}c`"), "ssss.sss");
        assert_eq!(shown("`${{a:1}}`"), "sss...n.ss");
        assert_eq!(shown("a.if"), "....");
        assert_eq!(shown("'open"), "sssss");
    }

    #[test]
    fn brackets() {
        let text: Vec<char> = "f(a, ')', [b])".chars().collect();
        assert_eq!(matching_bracket(&text, 1), Some(13));
        assert_eq!(matching_bracket(&text, 14), Some(1));
        assert_eq!(matching_bracket(&text, 0), None);
    }
}
