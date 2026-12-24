//! Development aid for the parser.
//!
//!     parse dump [--ts] [--module] FILE       print the tree
//!     parse bench FILE                        measure throughput
//!     parse regexps LIST                      print literals of listed files
//!     parse compare LIST                      lines of `file.ts<TAB>stripped.js`:
//!                                             check that both give one tree

use opon_syntax::ast::{Program, SourceKind};
use opon_syntax::names::Names;
use opon_syntax::{ParseOptions, parse_wtf8};
use std::time::Instant;

fn options(ts: bool, module: bool) -> ParseOptions {
    ParseOptions {
        kind: if module {
            SourceKind::Module
        } else {
            SourceKind::Script
        },
        typescript: ts,
        ..ParseOptions::default()
    }
}

/// The debug form without spans and without the empty statements that erased
/// declarations leave.
fn normalised(program: &Program) -> String {
    let text = format!("{:?}", (&program.body, &program.module, program.flags));
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = rest.find("Span {") {
        out.push_str(&rest[..at]);
        let end = rest[at..].find('}').unwrap();
        rest = &rest[at + end + 1..];
    }
    out.push_str(rest);
    out.replace("Stmt { kind: Empty, span:  }, ", "")
        .replace(", Stmt { kind: Empty, span:  }", "")
        .replace("Stmt { kind: Empty, span:  }", "")
}

fn compare(list: &str) {
    let (mut same, mut bad) = (0, 0);
    for line in std::fs::read_to_string(list).unwrap().lines() {
        let (ts, js) = line.split_once('\t').unwrap();
        let (a, b) = (std::fs::read(ts).unwrap(), std::fs::read(js).unwrap());
        let mut names = Names::new();
        let original = parse_wtf8(&a, &mut names, &options(true, true));
        let stripped = parse_wtf8(&b, &mut names, &options(false, true));
        let problem = match (original, stripped) {
            (Ok(x), Ok(y)) => {
                let (x, y) = (normalised(&x), normalised(&y));
                if x == y {
                    same += 1;
                    continue;
                }
                let at = x.bytes().zip(y.bytes()).take_while(|(p, q)| p == q).count();
                let cut = |s: &str| {
                    s.get(at.saturating_sub(80)..(at + 80).min(s.len()))
                        .map(String::from)
                };
                format!("trees differ\n  ts {:?}\n  js {:?}", cut(&x), cut(&y))
            }
            (Err(e), Ok(_)) => format!("{:?}: {}", e.position(&a), e.message),
            (Ok(_), Err(e)) => format!("stripped only: {:?}: {}", e.position(&b), e.message),
            (Err(e), Err(_)) => format!("both: {:?}: {}", e.position(&a), e.message),
        };
        bad += 1;
        println!("{ts}: {problem}");
    }
    println!("{same} same, {bad} different");
}

fn bench(path: &str) {
    let source = std::fs::read(path).unwrap();
    let megabytes = source.len() as f64 / 1e6;
    let mut times = Vec::new();
    for _ in 0..40 {
        let mut names = Names::new();
        let start = Instant::now();
        let program = parse_wtf8(&source, &mut names, &options(false, false)).unwrap();
        let parsed = start.elapsed().as_secs_f64();
        drop(program);
        times.push((parsed, start.elapsed().as_secs_f64()));
    }
    times.sort_by(|a, b| a.0.total_cmp(&b.0));
    let best = |f: fn(&(f64, f64)) -> f64| times.iter().map(f).fold(f64::MAX, f64::min);
    println!(
        "{megabytes:.2} MB: median {:.0} MB/s, best {:.0} MB/s, best with drop {:.0} MB/s",
        megabytes / times[times.len() / 2].0,
        megabytes / best(|t| t.0),
        megabytes / best(|t| t.1),
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let path = args.last().expect("a file");
    match args[0].as_str() {
        "bench" => bench(path),
        "compare" => compare(path),
        "regexps" => {
            for file in std::fs::read_to_string(path).unwrap().lines() {
                let mut names = Names::new();
                let source = std::fs::read(file).unwrap();
                if let Ok(program) = parse_wtf8(&source, &mut names, &options(false, false)) {
                    for r in &program.regexps {
                        let (p, f) = (names.display(r.pattern), names.display(r.flags));
                        println!("{file}\t{f}\t{p}");
                    }
                }
            }
        }
        _ => {
            let source = std::fs::read(path).unwrap();
            let mut names = Names::new();
            match parse_wtf8(&source, &mut names, &options(has("--ts"), has("--module"))) {
                Ok(program) => println!("{program:#?}"),
                Err(e) => {
                    let at = e.position(&source);
                    println!(
                        "{path}:{}:{}: {:?}: {}",
                        at.line, at.column, e.kind, e.message
                    );
                    std::process::exit(1);
                }
            }
        }
    }
}
