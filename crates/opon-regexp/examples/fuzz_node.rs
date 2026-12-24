//! Differential fuzzing against V8: random patterns and inputs, comparing
//! syntax-error verdicts, matches and captures.
//!
//!     cargo run --release --example fuzz_node -- [seconds] [seed]
//!
//! Prints each mismatch and exits with 1 if there was one. Patterns with
//! features Node lacks are not generated.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use opon_regexp::{Flags, Limits, Scratch, UNSET, compile};

/// Reads `pattern flags input lastIndex` lines (UTF-16 as hex) and answers
/// each with `E message`, `N`, `M start,end;...`, or `T` if it takes too long.
const DRIVER: &str = r#"
const text = h => { let s = ''; for (let i = 0; i < h.length; i += 4) s += String.fromCharCode(parseInt(h.substr(i, 4), 16)); return s; };
const run = line => {
  const [p, f, s, at] = line.split(' ');
  let re;
  try { re = new RegExp(text(p.slice(1)), f.slice(1) + 'd'); } catch (e) {
return 'E ' + e.message.slice('Invalid regular expression: //d: '.length + text(p.slice(1)).length + f.length - 1);
  }
  re.lastIndex = +at;
  const m = re.exec(text(s.slice(1)));
  if (!m) return 'N';
  return 'M ' + Array.from(m.indices, r => r ? r[0] + ',' + r[1] : '-').join(';');
};
const vm = require('vm');
const work = globalThis.work = { lines: [], out: [], at: 0, run };
const script = new vm.Script('for (; work.at < work.lines.length; work.at++) work.out[work.at] = work.run(work.lines[work.at])');
let rest = '';
process.stdin.on('data', d => {
  rest += d;
  const lines = rest.split('\n');
  rest = lines.pop();
  work.lines = lines;
  work.out = [];
  work.at = 0;
  while (work.at < lines.length) {
    try { script.runInThisContext({ timeout: 300 }); } catch { if (work.at < lines.length) work.out[work.at++] = 'T'; }
  }
  if (lines.length) process.stdout.write(work.out.join('\n') + '\n');
});
"#;

/// Mismatches printed per kind.
const SHOWN: usize = 12;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545F4914F6CDD1D) >> 16
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    fn pick<'a, T: ?Sized>(&mut self, from: &[&'a T]) -> &'a T {
        from[self.below(from.len())]
    }
}

const COMMON: &[&str] = &[
    "a", "a", "a", "b", "b", "c", "A", "B", "0", "1", "_", " ", "-", "\n",
];
const RARE: &[&str] = &[
    "é", "É", "ß", "ẞ", "ſ", "s", "S", "k", "K", "\u{212A}", "σ", "ς", "Σ", "İ", "ı", "i", "I",
    "😀", "😁", "𐐀", "𐐨", "\u{2028}", "\r", "ÿ", "Ÿ", "µ", "μ", "Μ", "ǅ", "ǆ", "Ǆ", "ᾳ", "ᾼ",
    "\u{345}", "ι", "\u{FEFF}", "中", "\u{E000}", "Ω", "Ω", "ω", "å", "Å",
];
const PROPERTIES: &[&str] = &[
    "L",
    "Lu",
    "Ll",
    "gc=Nd",
    "Script=Greek",
    "scx=Latin",
    "Alphabetic",
    "ASCII",
    "Any",
    "Emoji",
    "White_Space",
    "Uppercase",
    "Lowercase",
    "Cased",
    "P",
    "S",
    "Cn",
    "Cs",
    "Lowercase_Letter",
    "General_Category=Uppercase_Letter",
    "Changes_When_Lowercased",
    "Foo",
    "sc=Foo",
    "lu",
];
const STRING_PROPERTIES: &[&str] = &["RGI_Emoji", "Basic_Emoji", "Emoji_Keycap_Sequence"];
/// Pieces for patterns that need not be well-formed.
const TOKENS: &[&str] = &[
    "a",
    "b",
    "1",
    "0",
    "(",
    ")",
    "[",
    "]",
    "{",
    "}",
    "|",
    "*",
    "+",
    "?",
    ".",
    "^",
    "$",
    "\\",
    "/",
    "-",
    ",",
    ":",
    "=",
    "!",
    "<",
    ">",
    "&",
    "&&",
    "--",
    "(?",
    "(?:",
    "(?=",
    "(?!",
    "(?<",
    "(?<=",
    "(?<!",
    "(?<a>",
    "(?<b>",
    "\\k<a>",
    "\\k<",
    "\\k",
    "\\1",
    "\\2",
    "\\0",
    "\\8",
    "\\07",
    "\\400",
    "\\u",
    "\\u{",
    "\\u0061",
    "\\u{61}",
    "\\ud83d",
    "\\ude00",
    "\\x",
    "\\x4",
    "\\x41",
    "\\c",
    "\\cA",
    "\\c1",
    "\\p",
    "\\p{L}",
    "\\P{L}",
    "\\p{",
    "\\p{RGI_Emoji}",
    "\\P{RGI_Emoji}",
    "\\q{",
    "\\q{ab|c}",
    "\\q{a}",
    "\\d",
    "\\D",
    "\\w",
    "\\W",
    "\\s",
    "\\b",
    "\\B",
    "\\-",
    "\\_",
    "\\a",
    "{1}",
    "{1,2}",
    "{2,1}",
    "{1,",
    "{,1}",
    "[^",
    "[a",
    "a-",
    "-z",
    "a-z",
    "[]",
    "[^]",
    "(?i:",
    "(?-i:",
    "(?i-s:",
    "(?ii:",
    "(?-:",
    "(?m-",
    "é",
    "😀",
    "~~",
    "!!",
    "@",
    "#",
    "``",
    "%",
    ";",
    "\n",
    "$$",
    "..",
    "**",
    "++",
    "??",
];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

struct Generator<'a> {
    rng: &'a mut Rng,
    out: Vec<u16>,
    unicode: bool,
    sets: bool,
    groups: usize,
    names: usize,
    exotic: bool,
}

impl Generator<'_> {
    fn put(&mut self, s: &str) {
        self.out.extend(s.encode_utf16());
    }

    fn char(&mut self) {
        if self.exotic && self.rng.one_in(2) {
            match self.rng.below(12) {
                0 => self.put("\\ud83d"),
                1 => self.put("\\ude00"),
                2 => self.out.push(0xD83D),
                3 => self.out.push(0xDE00),
                4 if self.unicode => self.put("\\u{1f600}"),
                5 => self.put("\\xe9"),
                _ => {
                    let c = self.rng.pick(RARE);
                    self.put(c);
                }
            }
            return;
        }
        let c = self.rng.pick(COMMON);
        if c == "-" {
            self.put("\\x2d")
        } else {
            self.put(c)
        }
    }

    fn escape(&mut self) {
        if self.unicode && self.rng.one_in(3) {
            let p = if self.sets && self.rng.one_in(6) {
                self.rng.pick(STRING_PROPERTIES)
            } else {
                self.rng.pick(PROPERTIES)
            };
            let head = if self.rng.one_in(3) { "\\P{" } else { "\\p{" };
            self.put(head);
            self.put(p);
            self.put("}");
        } else {
            let e = self
                .rng
                .pick(&["\\d", "\\D", "\\w", "\\W", "\\s", "\\S", "\\w", "\\d"]);
            self.put(e);
        }
    }

    fn class(&mut self, depth: usize) {
        let head = if self.rng.one_in(3) { "[^" } else { "[" };
        self.put(head);
        if self.sets && self.rng.one_in(2) {
            let op = self.rng.pick(&["--", "&&", ""]);
            for i in 0..self.rng.below(3) + 1 {
                if i > 0 {
                    self.put(op);
                }
                match self.rng.below(6) {
                    0 if depth < 3 => self.class(depth + 1),
                    1 => {
                        self.put("\\q{");
                        for _ in 0..self.rng.below(5) {
                            if self.rng.one_in(3) {
                                self.put("|")
                            } else {
                                self.char()
                            }
                        }
                        self.put("}");
                    }
                    2 | 3 => self.escape(),
                    _ => self.char(),
                }
            }
        } else {
            for _ in 0..self.rng.below(4) {
                match self.rng.below(7) {
                    0 => self.escape(),
                    1 => self.put("a-c"),
                    2 => {
                        self.char();
                        self.put("-");
                        self.char();
                    }
                    _ => self.char(),
                }
            }
        }
        self.put("]");
    }

    fn quantifier(&mut self) {
        let q = self.rng.pick(&[
            "*", "+", "?", "{2}", "{1,2}", "{0,1}", "{2,}", "{0}", "{0,2}", "{3,5}", "{1,30}",
            "{20,}", "*", "+", "?",
        ]);
        self.put(q);
        if self.rng.one_in(3) {
            self.put("?");
        }
    }

    fn atom(&mut self, depth: usize) {
        let quantifiable = match self.rng.below(if depth > 0 { 28 } else { 13 }) {
            0 => {
                self.put(".");
                true
            }
            1 | 2 => {
                self.escape();
                true
            }
            3 | 4 => {
                self.class(0);
                true
            }
            5 => {
                let a = self.rng.pick(&["^", "$", "\\b", "\\B"]);
                self.put(a);
                false
            }
            6 if self.rng.one_in(2) => {
                let n = self.rng.below(self.groups + 1) + 1;
                self.put(&format!("\\{n}"));
                if !self.unicode && n > self.groups {
                    self.put("(?:)");
                }
                true
            }
            7 if self.names > 0 && self.rng.one_in(2) => {
                let n = self.rng.below(self.names);
                self.put(&format!("\\k<n{n}>"));
                true
            }
            13..=16 => {
                self.groups += 1;
                self.put("(");
                self.disjunction(depth - 1);
                self.put(")");
                true
            }
            17..=20 => {
                self.put("(?:");
                self.disjunction(depth - 1);
                self.put(")");
                true
            }
            21 | 22 => {
                let ahead = self.rng.one_in(2);
                let head = if ahead {
                    self.rng.pick(&["(?=", "(?!"])
                } else {
                    self.rng.pick(&["(?<=", "(?<!"])
                };
                self.put(head);
                self.disjunction(depth - 1);
                self.put(")");
                ahead && !self.unicode
            }
            23 => {
                self.groups += 1;
                // Names repeat now and then; mostly that is an error.
                let n = if self.rng.one_in(3) {
                    self.rng.below(self.names + 1)
                } else {
                    self.names
                };
                self.names = self.names.max(n + 1);
                self.put(&format!("(?<n{n}>"));
                self.disjunction(depth - 1);
                self.put(")");
                true
            }
            24 => {
                let head = self.rng.pick(&[
                    "(?i:", "(?-i:", "(?s:", "(?m:", "(?ims:", "(?-ims:", "(?i-s:",
                ]);
                self.put(head);
                self.disjunction(depth - 1);
                self.put(")");
                true
            }
            _ => {
                self.char();
                true
            }
        };
        if quantifiable && self.rng.one_in(3) {
            self.quantifier();
        }
    }

    fn disjunction(&mut self, depth: usize) {
        loop {
            for _ in 0..self.rng.below(4) + usize::from(!self.rng.one_in(6)) {
                self.atom(depth);
            }
            if !self.rng.one_in(3) {
                break;
            }
            self.put("|");
        }
    }
}

struct Case {
    pattern: Vec<u16>,
    flags: String,
    input: Vec<u16>,
    last_index: usize,
}

fn generate(rng: &mut Rng) -> Case {
    let mut flags = String::new();
    for f in ["g", "i", "m", "s", "y"] {
        if rng.one_in(if f == "i" { 2 } else { 5 }) {
            flags.push_str(f);
        }
    }
    let mode = rng.pick(&["", "", "u", "v"]);
    flags.push_str(mode);
    let exotic = rng.one_in(2);
    let pattern = if rng.one_in(5) {
        (0..rng.below(8) + 1)
            .flat_map(|_| wide(rng.pick(TOKENS)))
            .collect()
    } else {
        let depth = rng.below(4);
        let (unicode, sets) = (!mode.is_empty(), mode == "v");
        let mut g = Generator {
            rng,
            out: Vec::new(),
            unicode,
            sets,
            groups: 0,
            names: 0,
            exotic,
        };
        g.disjunction(depth);
        g.out
    };
    let mut input = Vec::new();
    // Longer inputs reach the vectorised loops, but only few of them, since
    // backtracking may be exponential.
    let len = if rng.one_in(12) {
        rng.below(90)
    } else {
        rng.below(14)
    };
    let small = rng.one_in(3);
    for _ in 0..len {
        if exotic && rng.one_in(3) {
            match rng.below(8) {
                0 => input.push(0xD83D),
                1 => input.push(0xDE00),
                _ => input.extend(wide(rng.pick(RARE))),
            }
        } else {
            input.extend(wide(rng.pick(if small { &["a", "b"] } else { COMMON })));
        }
    }
    let last_index = if flags.contains(['g', 'y']) && rng.one_in(2) {
        rng.below(input.len() + 2)
    } else {
        0
    };
    Case {
        pattern,
        flags,
        input,
        last_index,
    }
}

fn hex(s: &[u16]) -> String {
    s.iter().map(|u| format!("{u:04x}")).collect()
}

fn describe(slots: Option<&[u32]>) -> String {
    let Some(slots) = slots else {
        return "N".into();
    };
    let groups = slots.as_chunks::<2>().0.iter();
    let groups = groups.map(|g| {
        if g[0] == UNSET {
            "-".into()
        } else {
            format!("{},{}", g[0], g[1])
        }
    });
    format!("M {}", groups.collect::<Vec<_>>().join(";"))
}

/// Our answer in the driver's format; `None` if matching takes too long to
/// ask Node.
fn answer(case: &Case, scratch: &mut Scratch) -> Option<String> {
    let units: Vec<u16> = wide(&case.flags);
    let flags = Flags::parse(&units).expect("generated flags are valid");
    let re = match compile(&case.pattern, flags) {
        Ok(re) => re,
        Err(e) => return Some(format!("E {}", e.message)),
    };
    let mut polls = 0;
    let mut interrupt = || {
        polls += 1;
        if polls > 100 {
            return std::ops::ControlFlow::Break(());
        }
        std::ops::ControlFlow::Continue(())
    };
    let mut limits = Limits {
        interrupt: Some(&mut interrupt),
        ..Limits::default()
    };
    let wide = re
        .exec(&case.input[..], case.last_index, scratch, &mut limits)
        .ok()?;
    let wide = describe(wide);
    let latin1: Option<Vec<u8>> = case.input.iter().map(|&u| u8::try_from(u).ok()).collect();
    if let Some(input) = latin1 {
        let narrow = re
            .exec(&input[..], case.last_index, scratch, &mut limits)
            .ok()?;
        let narrow = describe(narrow);
        if narrow != wide {
            return Some(format!("latin1 {narrow} but utf16 {wide}"));
        }
    }
    Some(wide)
}

/// Sorts mismatches, setting apart those that known bugs of V8 explain.
fn classify(case: &Case, ours: &str, theirs: &str) -> &'static str {
    let pattern = String::from_utf16_lossy(&case.pattern);
    match (ours.starts_with('E'), theirs.starts_with('E')) {
        (true, true) => return "message",
        // V8 allows a name inside a group of the same name after a `|`.
        (true, false) if ours.contains("Duplicate") => return "nested-name(V8)",
        (true, false) | (false, true) => return "verdict",
        _ => {}
    }
    let start = theirs
        .strip_prefix("M ")
        .and_then(|m| m.split(',').next()?.parse().ok());
    if let Some(at @ 1..) = start
        && case.flags.contains(['u', 'v'])
        && case.input.get(at).is_some_and(|u| u & 0xFC00 == 0xDC00)
        && case.input[at - 1] & 0xFC00 == 0xD800
    {
        // V8 tries empty matches inside surrogate pairs.
        return "inside-pair(V8)";
    }
    // `/(?i:1|[A]B)/` does not match "ab" in V8, and `/(?i:a)\W/v` misjudges
    // U+212A.
    if ["(?i", "(?-i", "(?m", "(?s"]
        .iter()
        .any(|m| pattern.contains(m))
    {
        return "modifiers(V8?)";
    }
    // `[^\q{a}]`, `\P{Lu}` and the like do not fold before complementing.
    if case.flags.contains('v') && case.flags.contains('i') {
        return "sets-ignore-case(V8?)";
    }
    "result"
}

fn main() {
    let mut args = std::env::args()
        .skip(1)
        .map(|a| a.parse::<u64>().expect("a number"));
    let time = Duration::from_secs(args.next().unwrap_or(30));
    let seed = args.next().unwrap_or(1);
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let mut node = Command::new("node")
        .args(["-e", DRIVER])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("node on PATH");
    let mut to_node = node.stdin.take().expect("piped");
    let mut from_node = BufReader::new(node.stdout.take().expect("piped"));
    let mut scratch = Scratch::new();
    let (mut total, mut errors, mut matches, mut slow) = (0u64, 0u64, 0u64, 0u64);
    let mut mismatches: BTreeMap<&str, Vec<(usize, String)>> = BTreeMap::new();
    let start = Instant::now();
    while start.elapsed() < time {
        let mut batch = Vec::new();
        let mut text = String::new();
        while batch.len() < 500 {
            let case = generate(&mut rng);
            let Some(ours) = answer(&case, &mut scratch) else {
                slow += 1;
                continue;
            };
            let (p, i) = (hex(&case.pattern), hex(&case.input));
            text.push_str(&format!("p{p} f{} s{i} {}\n", case.flags, case.last_index));
            batch.push((case, ours));
        }
        to_node.write_all(text.as_bytes()).expect("node reads");
        for (case, ours) in batch {
            let mut theirs = String::new();
            from_node.read_line(&mut theirs).expect("node answers");
            let theirs = theirs.trim_end_matches('\n');
            if theirs == "T" {
                slow += 1;
                continue;
            }
            total += 1;
            errors += u64::from(ours.starts_with('E'));
            matches += u64::from(ours.starts_with('M'));
            if ours == theirs {
                continue;
            }
            let kind = classify(&case, &ours, theirs);
            let mut text = format!(
                "/{}/{} on {:?} at {}\n    ours  {ours}\n    node  {theirs}",
                String::from_utf16_lossy(&case.pattern).escape_debug(),
                case.flags,
                String::from_utf16_lossy(&case.input),
                case.last_index,
            );
            if case
                .pattern
                .iter()
                .chain(&case.input)
                .any(|u| u & 0xF800 == 0xD800)
            {
                text.push_str(&format!(
                    "\n    units {} / {}",
                    hex(&case.pattern),
                    hex(&case.input)
                ));
            }
            let size = case.pattern.len() + case.input.len();
            mismatches.entry(kind).or_default().push((size, text));
        }
    }
    drop(to_node);
    let _ = node.wait();
    println!(
        "{total} cases ({errors} syntax errors, {matches} matches), {slow} too slow to compare"
    );
    for (kind, list) in &mut mismatches {
        println!("{} {kind} mismatches, the shortest:", list.len());
        list.sort();
        list.iter()
            .take(SHOWN)
            .for_each(|(_, text)| println!("  {text}"));
    }
    if !mismatches.is_empty() {
        std::process::exit(1);
    }
}
