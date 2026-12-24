//! Compares matching speed with Node.
//!
//!     cargo run --release --example bench -- <scratch-dir> [filter]
//!
//! Each case counts all matches in a text. Node runs `re.test(s)` with the
//! flag `g`, which creates no match objects, so both sides time the matcher
//! and the loop around it. Texts named `wide-` are matched as UTF-16.

use std::fmt::Write as _;
use std::process::Command;
use std::time::{Duration, Instant};

use opon_regexp::{Flags, Input, Limits, Regex, Scratch, compile};

const NODE: &str = r#"
const fs = require('fs');
const [, dir, ...cases] = process.argv;
for (const c of cases) {
  const [name, pattern, flags] = JSON.parse(c);
  const wide = name.startsWith('wide-');
  const s = fs.readFileSync(dir + '/' + name.replace('wide-', ''), 'latin1') + (wide ? '\u4e2d' : '');
  const re = new RegExp(pattern, flags);
  let best = Infinity, n = 0, spent = 0;
  while (spent < 600) {
    const t = process.hrtime.bigint();
    n = 0;
    re.lastIndex = 0;
    while (re.test(s)) n++;
    const d = Number(process.hrtime.bigint() - t) / 1e6;
    spent += d;
    best = Math.min(best, d);
  }
  console.log(n + ' ' + best);
}
"#;

struct Rng(u32);

impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % n
    }
}

/// FASTA-like text: lines of 60 with a header now and then.
fn dna(len: usize) -> String {
    let mut rng = Rng(42);
    let mut s = String::from(">ONE Homo sapiens alu\n");
    for i in 0..len {
        s.push(b"aaacgtttggc"[rng.below(11) as usize] as char);
        if i % 60 == 59 {
            s.push('\n');
        }
        if i % 300_000 == 299_999 {
            s.push_str("\n>TWO IUB ambiguity codes\n");
        }
    }
    s
}

fn english(len: usize) -> String {
    const WORDS: &[&str] = &[
        "the",
        "of",
        "and",
        "a",
        "to",
        "in",
        "he",
        "Holmes",
        "that",
        "was",
        "it",
        "his",
        "is",
        "with",
        "I",
        "as",
        "had",
        "have",
        "you",
        "not",
        "be",
        "her",
        "which",
        "Sherlock",
        "upon",
        "there",
        "remarkable",
        "singular",
        "said",
        "Watson",
        "investigation",
        "from",
        "one",
        "could",
        "been",
    ];
    let mut rng = Rng(7);
    let mut s = String::new();
    while s.len() < len {
        s.push_str(WORDS[rng.below(WORDS.len() as u32) as usize]);
        s.push_str(match rng.below(14) {
            0 => ", ",
            1 => ".\n",
            _ => " ",
        });
        if rng.below(400) == 0 {
            write!(s, "john.doe{}@mail.example.com ", rng.below(99)).unwrap();
        }
        if rng.below(300) == 0 {
            write!(
                s,
                "{}-0{}-1{} ",
                1900 + rng.below(120),
                1 + rng.below(9),
                rng.below(9)
            )
            .unwrap();
        }
    }
    s
}

fn count(re: &Regex, s: Input, scratch: &mut Scratch) -> usize {
    let (mut n, mut at) = (0, 0);
    let mut limits = Limits::default();
    while let Ok(Some(slots)) = re.exec(s, at, scratch, &mut limits) {
        n += 1;
        at = slots[1] as usize + usize::from(slots[0] == slots[1]);
    }
    n
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("usage: bench <scratch-dir> [filter]");
    let filter = args.next().unwrap_or_default();
    let texts = [
        ("dna", dna(1_000_000)),
        ("english", english(1_000_000)),
        ("as", format!("{}c", "a".repeat(22))),
        ("aab", "aaaaaaab ".repeat(20_000)),
        (
            "json",
            r#"{"name": "a \"quoted\" value", "n": -12.5e3, "list": [1, 2, 3]} "#.repeat(8000),
        ),
    ];
    for (name, text) in &texts {
        std::fs::write(format!("{dir}/{name}"), text).expect("scratch directory is writable");
    }
    let cases: &[(&str, &str, &str, &str)] = &[
        ("redux clean", "dna", r">.*\n|\n", "g"),
        ("redux 1", "dna", "agggtaaa|tttaccct", "gi"),
        ("redux 2", "dna", "[cgt]gggtaaa|tttaccc[acg]", "gi"),
        ("redux 3", "dna", "a[act]ggtaaa|tttacc[agt]t", "gi"),
        ("redux 5", "dna", "agg[act]taaa|ttta[agt]cct", "gi"),
        ("redux 9", "dna", "agggtaa[cgt]|[acg]ttaccct", "gi"),
        ("redux tHa[Nt]", "dna", "tHa[Nt]", "g"),
        ("redux aND|caN", "dna", "aND|caN|Ha[DS]|WaS", "g"),
        ("redux <[^>]*>", "dna", "<[^>]*>", "g"),
        ("words", "english", r"\b\w+\b", "g"),
        ("words, captured", "english", r"(\w+)\s(\w+)", "g"),
        ("email", "english", r"[\w.+-]+@[\w-]+\.[\w.-]+", "g"),
        ("ISO date", "english", r"(\d{4})-(\d{2})-(\d{2})", "g"),
        ("literal", "english", "Sherlock", "g"),
        ("literal, i", "english", "sherlock", "gi"),
        ("alternatives", "english", "Sherlock|Holmes|Watson", "g"),
        (
            "alternatives, i",
            "english",
            "sherlock|holmes|watson|investigation",
            "gi",
        ),
        ("suffix", "english", r"\w+ing\b|\w+tion\b", "g"),
        ("lazy", "english", "Holmes.*?Watson", "g"),
        ("line", "english", "^.*Holmes.*$", "gm"),
        ("rare in class", "english", "[^,.\\n]+,", "g"),
        ("(a+)+b fails", "as", "(a+)+b", "g"),
        ("(a+)+b matches", "aab", "(a+)+b", "g"),
        ("(?:a|b)*?c fails", "as", "(?:a|b)*?d", "g"),
        (
            "JSON tokens",
            "json",
            r#""(?:[^"\\]|\\.)*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|[{}\[\]:,]|\s+"#,
            "g",
        ),
        ("lookbehind", "english", r"(?<=said )\w+", "g"),
        ("backreference", "english", r"\b(\w+) \1\b", "g"),
        ("UTF-16 words", "wide-english", r"\b\w+\b", "g"),
        ("UTF-16 literal", "wide-english", "Sherlock", "g"),
        (
            "UTF-16 redux 2",
            "wide-dna",
            "[cgt]gggtaaa|tttaccc[acg]",
            "gi",
        ),
        ("UTF-16 [^,]+ u", "wide-english", "[^,.\\n]+,", "gu"),
        ("UTF-16 \\p{L}+ u", "wide-english", r"\p{L}+", "gu"),
        ("\\p{Lu}\\p{L}* u", "english", r"\p{Lu}\p{L}*", "gu"),
    ];
    let cases: Vec<_> = cases.iter().filter(|c| c.0.contains(&filter)).collect();
    let mut scratch = Scratch::new();
    let mut ours = Vec::new();
    for (_, text, pattern, flags) in &cases {
        let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let flags = Flags::parse(&units(flags)).expect("valid flags");
        let re = compile(&units(pattern), flags).expect("valid pattern");
        let name = text.trim_start_matches("wide-");
        let s = &texts.iter().find(|t| t.0 == name).expect("known text").1;
        let wide = units(&format!("{s}中"));
        let input = if name == *text {
            Input::from(s.as_bytes())
        } else {
            Input::from(&wide[..])
        };
        let (mut best, mut spent, mut n) = (Duration::MAX, Duration::ZERO, 0);
        while spent < Duration::from_millis(600) {
            let start = Instant::now();
            n = count(&re, input, &mut scratch);
            best = best.min(start.elapsed());
            spent += start.elapsed();
        }
        ours.push((n, best.as_secs_f64() * 1e3));
    }
    let mut node = Command::new("node");
    node.args(["-e", NODE, &dir]);
    for (_, text, pattern, flags) in &cases {
        node.arg(format!("[{text:?},{pattern:?},{flags:?}]"));
    }
    let out = node.output().expect("node on PATH");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = String::from_utf8(out.stdout).expect("text");
    println!(
        "{:<20} {:>8} {:>10} {:>10} {:>8}",
        "case", "matches", "opon ms", "node ms", "node/us"
    );
    for ((case, (n, ms)), theirs) in cases.iter().zip(ours).zip(out.lines()) {
        let (m, node) = theirs.split_once(' ').expect("two fields");
        let node: f64 = node.parse().expect("a number");
        let note = if m == n.to_string() {
            ""
        } else {
            "  COUNTS DIFFER"
        };
        println!(
            "{:<20} {n:>8} {ms:>10.4} {node:>10.4} {:>8.2}{note}",
            case.0,
            node / ms
        );
    }
}
