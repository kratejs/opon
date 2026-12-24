//! Checks the Unicode tables.
//!
//! The conformance test for normalisation needs `NormalizationTest.txt` in
//! `$OPON_UCD`; case mappings are compared with Node if it is on the PATH and
//! has the same Unicode version. Without them those tests do nothing.

use std::io::Write;
use std::process::{Command, Stdio};

use opon_regexp::unicode::{self, Form, normalize};

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

#[test]
fn normalisation_conformance() {
    let Ok(dir) = std::env::var("OPON_UCD") else {
        eprintln!("OPON_UCD is not set, nothing checked");
        return;
    };
    let text = std::fs::read_to_string(format!("{dir}/NormalizationTest.txt")).unwrap();
    let mut listed = vec![false; 0x110000];
    let (mut part1, mut checks) = (false, 0);
    for line in text.lines() {
        if line.starts_with('@') {
            part1 = line.starts_with("@Part1");
        }
        let line = line.split('#').next().unwrap();
        if line.is_empty() || line.starts_with('@') {
            continue;
        }
        let columns: Vec<Vec<u16>> = line
            .split(';')
            .take(5)
            .map(|c| {
                let mut out = Vec::new();
                for c in c.split_whitespace() {
                    let c = u32::from_str_radix(c, 16).unwrap();
                    listed[c as usize] |= part1;
                    unicode::push_code_point(&mut out, c);
                }
                out
            })
            .collect();
        for (i, c) in columns.iter().enumerate() {
            let canonical = if i < 3 { 0 } else { 2 };
            assert_eq!(
                normalize(c, Form::Nfc),
                columns[1 + canonical],
                "NFC {line}"
            );
            assert_eq!(
                normalize(c, Form::Nfd),
                columns[2 + canonical],
                "NFD {line}"
            );
            assert_eq!(normalize(c, Form::Nfkc), columns[3], "NFKC {line}");
            assert_eq!(normalize(c, Form::Nfkd), columns[4], "NFKD {line}");
            checks += 4;
        }
    }
    // Everything part 1 does not list is unaffected by every form.
    for c in (0..0x110000).filter(|&c| !listed[c as usize]) {
        let mut s = Vec::new();
        unicode::push_code_point(&mut s, c);
        for form in [Form::Nfc, Form::Nfd, Form::Nfkc, Form::Nfkd] {
            assert_eq!(normalize(&s, form), s, "{c:x}");
            checks += 1;
        }
    }
    println!("{checks} checks");
}

#[test]
fn normalisation() {
    let nfc = |s: &str| String::from_utf16(&normalize(&units(s), Form::Nfc)).unwrap();
    assert_eq!(nfc("abc e\u{301}"), "abc é");
    // The character before the first interesting one takes part.
    assert_eq!(nfc("e\u{327}\u{301}"), "\u{229}\u{301}");
    assert_eq!(nfc("\u{1100}\u{1161}\u{11A8}"), "각");
    assert_eq!(normalize(&units("ﬁ"), Form::Nfkd), units("fi"));
    assert_eq!(normalize(&[0xD800, 0x301], Form::Nfc), [0xD800, 0x301]);
    assert!(unicode::is_normalized(&units("é"), Form::Nfc));
    assert!(!unicode::is_normalized(&units("é"), Form::Nfd));
}

#[test]
fn case_mapping() {
    let lower = |s: &str| String::from_utf16(&unicode::to_lowercase(&units(s))).unwrap();
    let upper = |s: &str| String::from_utf16(&unicode::to_uppercase(&units(s))).unwrap();
    assert_eq!(
        lower("ΑΣ ΑΣΑ Σ Α\u{345}Σ\u{301}."),
        "ας ασα σ α\u{345}ς\u{301}."
    );
    assert_eq!(lower("İ𐐀"), "i\u{307}𐐨");
    assert_eq!(upper("straße ﬃ ŉ 𐐨ᾳ"), "STRASSE FFI ʼN 𐐀ΑΙ");
    assert_eq!(unicode::canonicalize_unit(0x17F), 0x17F);
    assert_eq!(unicode::canonicalize_unit(0xDF), 0xDF);
    assert_eq!(unicode::fold_simple(0x212A), 0x6B);
}

#[test]
fn identifiers_and_spaces() {
    assert!(unicode::is_id_start(0x61) && !unicode::is_id_start(0x30));
    assert!(unicode::is_id_continue(0x5F) && unicode::is_id_continue(0xE0100));
    assert!(unicode::is_id_start(0x2F800) && !unicode::is_id_start(0x10FFFF));
    let spaces: Vec<u32> = (0..0x110000)
        .filter(|&c| unicode::is_white_space(c))
        .collect();
    let listed = unicode::property("White_Space", None).unwrap();
    assert_eq!(
        spaces,
        listed
            .into_iter()
            .flat_map(|(a, b)| a..=b)
            .collect::<Vec<_>>()
    );
    for (name, test) in [
        ("ID_Start", unicode::is_id_start as fn(u32) -> bool),
        ("ID_Continue", unicode::is_id_continue),
        ("Cased", unicode::is_cased),
        ("Case_Ignorable", unicode::is_case_ignorable),
    ] {
        let mut at = 0;
        for (a, b) in unicode::property(name, None).unwrap() {
            assert!(
                (at..a).all(|c| !test(c)) && (a..=b).all(test),
                "{name} {a:x}"
            );
            at = b + 1;
        }
        assert!((at..0x110000).all(|c| !test(c)), "{name}");
    }
}

/// Prints upper, lower and folded form of every code point, and the lower
/// case of strings around a sigma.
const NODE: &str = r#"
if (process.versions.unicode !== process.argv[1]) process.exit(9);
const hex = s => { let r = ''; for (let i = 0; i < s.length; i++) r += s.charCodeAt(i).toString(16) + ' '; return r; };
const out = [];
for (let c = 0; c < 0x110000; c++) {
  const s = String.fromCodePoint(c);
  const a = hex(s.toUpperCase()), b = hex(s.toLowerCase());
  const sigma = hex(('A' + s + '\u03a3').toLowerCase()) + '/' + hex(('A\u03a3' + s).toLowerCase());
  out.push(a + ';' + b + ';' + sigma);
}
process.stdout.write(out.join('\n'));
"#;

#[test]
fn case_mapping_agrees_with_node() {
    let version = unicode::VERSION.trim_end_matches(".0");
    let version = if version.contains('.') {
        version.into()
    } else {
        format!("{version}.0")
    };
    let node = Command::new("node")
        .args(["-e", NODE, &version])
        .stderr(Stdio::null())
        .output();
    let Some(out) = node.ok().filter(|o| o.status.success()) else {
        eprintln!("no Node with Unicode {version}, nothing checked");
        return;
    };
    let hex = |s: Vec<u16>| s.iter().map(|u| format!("{u:x} ")).collect::<String>();
    let text = String::from_utf8(out.stdout).unwrap();
    let mut count = 0;
    for (c, theirs) in (0..0x110000).zip(text.lines()) {
        let mut s = Vec::new();
        unicode::push_code_point(&mut s, c);
        let around = |before: &[u16], after: &[u16]| {
            hex(unicode::to_lowercase(&[before, &s, after].concat()))
        };
        let ours = format!(
            "{};{};{}/{}",
            hex(unicode::to_uppercase(&s)),
            hex(unicode::to_lowercase(&s)),
            around(&[0x41], &[0x3A3]),
            around(&[0x41, 0x3A3], &[])
        );
        assert_eq!(ours, theirs, "U+{c:04X}");
        count += 1;
    }
    assert_eq!(count, 0x110000);
    std::io::stdout().flush().unwrap();
}
