//! The interface, limits, and semantics that the other suites do not reach.

use std::ops::ControlFlow;

use opon_regexp::{ExecError, Flags, Limits, Regex, Scratch, UNSET, compile};

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn regex(pattern: &str, flags: &str) -> Regex {
    let flags = Flags::parse(&units(flags)).expect("valid flags");
    compile(&units(pattern), flags).unwrap_or_else(|e| panic!("/{pattern}/: {e}"))
}

/// The capture slots of a match, which both encodings must agree on.
fn run(pattern: &str, flags: &str, input: &str, at: usize) -> Option<Vec<u32>> {
    let re = regex(pattern, flags);
    let mut scratch = Scratch::new();
    let mut limits = Limits::default();
    let wide = units(input);
    let found = re
        .exec(&wide[..], at, &mut scratch, &mut limits)
        .unwrap()
        .map(<[u32]>::to_vec);
    if let Some(narrow) = wide
        .iter()
        .map(|&u| u8::try_from(u).ok())
        .collect::<Option<Vec<u8>>>()
    {
        let narrow = re.exec(&narrow[..], at, &mut scratch, &mut limits).unwrap();
        assert_eq!(narrow, found.as_deref(), "/{pattern}/{flags} on {input:?}");
    }
    found
}

fn error(pattern: &str, flags: &str) -> (&'static str, usize) {
    let flags = Flags::parse(&units(flags)).expect("valid flags");
    let e = compile(&units(pattern), flags).expect_err(pattern);
    (e.message, e.offset)
}

const NO: u32 = UNSET;

#[test]
fn flags() {
    let parse = |s: &str| Flags::parse(&units(s));
    assert_eq!(parse(""), Some(Flags::default()));
    assert!(parse("dgimsuy").is_some_and(|f| f.full_unicode() && f.sticky && f.has_indices));
    assert!(parse("dgimsvy").is_some_and(|f| f.full_unicode() && f.unicode_sets));
    for bad in ["gg", "uv", "vu", "x", "G", "é", "g "] {
        assert_eq!(parse(bad), None, "{bad}");
    }
}

#[test]
fn errors_have_v8_messages_and_offsets() {
    assert_eq!(error("a(", ""), ("Unterminated group", 2));
    assert_eq!(error("ab)", ""), ("Unmatched ')'", 2));
    assert_eq!(error("ab**", ""), ("Nothing to repeat", 3));
    assert_eq!(
        error("[b-a]", ""),
        ("Range out of order in character class", 1)
    );
    assert_eq!(
        error("(?<a>.)(?<a>.)", "").0,
        "Duplicate capture group name"
    );
    assert_eq!(
        error("\\k<b>(?<a>.)", ""),
        ("Invalid named capture referenced", 0)
    );
    assert_eq!(error("x\\p{Nope}", "u"), ("Invalid property name", 1));
    // Compared exactly, beyond any integer type.
    let huge = "9".repeat(40);
    assert_eq!(
        error(&format!("a{{{huge},{}8}}", "9".repeat(39)), "").0,
        "numbers out of order in {} quantifier"
    );
    regex(&format!("a{{{}8,{huge}}}", "9".repeat(39)), "");
}

#[test]
fn names() {
    let re = regex("(?<𝒜>.)(.)|(?<b>.)(?<𝒜>.)|(?<\\u0063>.)", "");
    assert_eq!(re.capture_count(), 6);
    let names: Vec<_> = re
        .group_names()
        .map(|(n, g)| (String::from_utf16_lossy(n), g.to_vec()))
        .collect();
    assert_eq!(
        names,
        [
            ("𝒜".into(), vec![1, 4]),
            ("b".into(), vec![3]),
            ("c".into(), vec![5])
        ]
    );
}

#[test]
fn captures_and_empty_iterations() {
    assert_eq!(
        run("(z)((a+)?(b+)?(c))*", "", "zaacbbbcac", 0),
        Some(vec![0, 10, 0, 1, 8, 10, 8, 9, NO, NO, 9, 10])
    );
    assert_eq!(run("(a*)*", "", "b", 0), Some(vec![0, 0, NO, NO]));
    assert_eq!(
        run("(?=(a+))a*b\\1", "", "baaabac", 0),
        Some(vec![3, 6, 3, 4])
    );
    assert_eq!(
        run("(.*?)a(?!(a+)b\\2c)\\2(.*)", "", "baaabaac", 0),
        Some(vec![0, 8, 0, 2, NO, NO, 3, 8])
    );
    assert_eq!(run("(?:a|(b))*", "", "ba", 0), Some(vec![0, 2, NO, NO]));
    assert_eq!(
        run("(?:(?=(a))|b)*?c", "", "abc", 0),
        Some(vec![1, 3, NO, NO])
    );
    assert_eq!(run("(?:a?){3}?b", "", "aab", 0), Some(vec![0, 3]));
}

#[test]
fn lookbehind_runs_backwards() {
    assert_eq!(
        run("(?<=(\\d+)(\\d+))$", "", "1053", 0),
        Some(vec![4, 4, 0, 1, 1, 4])
    );
    assert_eq!(run("(?<=\\1(.))b", "", "aab", 0), Some(vec![2, 3, 1, 2]));
    assert_eq!(run("(?<=😀.)b", "u", "😀ab", 0), Some(vec![3, 4]));
    assert_eq!(run("(?<=\\$)\\d+", "g", "1 $42", 3), Some(vec![3, 5]));
}

#[test]
fn unicode_positions() {
    // An index inside a pair means the start of the pair.
    assert_eq!(run("^|\\udf06", "gu", "𝌆", 1), Some(vec![0, 0]));
    assert_eq!(run(".", "y", "𝌆", 1), Some(vec![1, 2]));
    assert_eq!(run(".", "uy", "𝌆", 1), Some(vec![0, 2]));
    assert_eq!(run("\\ud834", "u", "𝌆", 0), None);
    assert_eq!(run("[^x]+?$", "u", "a𝌆", 0), Some(vec![0, 3]));
    assert_eq!(run("a", "", "b", 5), None);
}

#[test]
fn buffer_boundaries() {
    assert_eq!(run("\\Ab", "um", "a\nb", 0), None);
    assert_eq!(run("b\\z", "um", "b\nb", 0), Some(vec![2, 3]));
    assert_eq!(run("\\Z", "u", "x\r\n", 0), Some(vec![1, 1]));
    assert_eq!(run("\\Z", "v", "x\n\n", 0), Some(vec![2, 2]));
    assert_eq!(run("\\A\\z", "", "Az", 0), Some(vec![0, 2]));
    assert_eq!(error("\\A*", "u").0, "Nothing to repeat");
}

#[test]
fn strings_in_classes_match_longest_first() {
    assert_eq!(run("^[\\q{a|abc|ab|}x]", "v", "abd", 0), Some(vec![0, 2]));
    assert_eq!(run("^[\\q{a|abc|ab|}x]bd", "v", "abd", 0), Some(vec![0, 3]));
    assert_eq!(
        run("(?<=^[\\q{bc|abc}])d", "v", "abcd", 0),
        Some(vec![3, 4])
    );
    assert_eq!(run("^\\p{RGI_Emoji}$", "v", "👨‍👩‍👧‍👦", 0), Some(vec![0, 11]));
}

#[test]
fn stickiness_can_be_overridden() {
    let re = regex("b", "y");
    let (mut scratch, mut limits) = (Scratch::new(), Limits::default());
    assert_eq!(re.exec(&b"ab"[..], 0, &mut scratch, &mut limits), Ok(None));
    let found = re.exec_sticky(&b"ab"[..], 0, false, &mut scratch, &mut limits);
    assert_eq!(found, Ok(Some(&[1, 2][..])));
}

#[test]
fn limits() {
    let text = format!("{}!", "a".repeat(100_000));
    let mut scratch = Scratch::new();
    let mut calls = 0;
    let mut interrupt = || {
        calls += 1;
        if calls == 3 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let mut limits = Limits {
        interrupt: Some(&mut interrupt),
        ..Limits::default()
    };
    let slow = regex("(?:a|ab?)*$", "");
    assert_eq!(
        slow.exec(&text.as_bytes()[99_940..], 0, &mut scratch, &mut limits),
        Err(ExecError::Interrupted)
    );
    assert_eq!(calls, 3);
    // Iterations that match nothing must poll too.
    let mut stop = || ControlFlow::Break(());
    let mut limits = Limits {
        interrupt: Some(&mut stop),
        ..Limits::default()
    };
    let empty = regex("(?:x*?(?!b)){4000000000}", "");
    assert_eq!(
        empty.exec(&b"a"[..], 0, &mut scratch, &mut limits),
        Err(ExecError::Interrupted)
    );

    let mut limits = Limits {
        max_backtrack_bytes: 10_000,
        ..Limits::default()
    };
    assert_eq!(
        slow.exec(text.as_bytes(), 0, &mut scratch, &mut limits),
        Err(ExecError::BacktrackLimit)
    );
    // A loop over one class needs one entry however long it runs.
    let mut scratch = Scratch::new();
    let greedy = regex("^.*[^]*?.*b", "");
    let mut limits = Limits {
        max_backtrack_bytes: 1000,
        ..Limits::default()
    };
    assert_eq!(
        greedy.exec(&text.as_bytes()[..300], 0, &mut scratch, &mut limits),
        Ok(None)
    );
}

#[test]
fn steady_state_allocates_nothing() {
    let re = regex("(?:(a)+(b|c))+x|a", "");
    let (mut scratch, mut limits) = (Scratch::new(), Limits::default());
    let text = "aabaac".repeat(50);
    re.exec(text.as_bytes(), 0, &mut scratch, &mut limits)
        .unwrap();
    let size = scratch.memory_size();
    for at in 0..text.len() {
        re.exec(text.as_bytes(), at, &mut scratch, &mut limits)
            .unwrap();
    }
    assert_eq!(scratch.memory_size(), size);
    scratch.shrink_to(0);
    assert!(scratch.memory_size() < 100);
}

#[test]
fn hostile_patterns() {
    let deep = |n: usize| format!("{}a{}", "(".repeat(n), ")".repeat(n));
    regex(&deep(900), "");
    assert_eq!(error(&deep(100_000), "").0, "Regular expression too large");
    assert_eq!(
        error(&"[".repeat(100_000), "v").0,
        "Regular expression too large"
    );
    assert_eq!(error(&"()".repeat(70_000), "").0, "Too many captures");
    regex(&"a|bc|".repeat(20_000), "i");
    regex(&format!("[\\q{{{}}}]", "ab".repeat(20_000)), "v");
    let strings: Vec<String> = (1..400).map(|n| "a".repeat(n)).collect();
    regex(&format!("[\\q{{{}}}]", strings.join("|")), "v");
    // Nested counts do not multiply the size of the program.
    let nested = (0..20).fold("ab".to_string(), |p, _| format!("(?:{p}){{9}}"));
    assert!(regex(&nested, "").memory_size() < 20_000);
}

#[test]
fn sharing() {
    fn shared<T: Send + Sync + Clone>(_: &T) {}
    let re = regex("\\p{L}+", "u");
    shared(&re);
    assert!(
        (500..50_000).contains(&re.memory_size()),
        "{}",
        re.memory_size()
    );
}

#[test]
fn long_inputs_reach_the_vector_loops() {
    let filler = "é-".repeat(40);
    for n in 0..70 {
        let pad = "x".repeat(n);
        let text = format!("{pad}{filler}needle{pad}\n");
        let at = (n + 80) as u32;
        let want = Some(vec![at, at + 6]);
        for (pattern, flags) in [
            ("needle", ""),
            ("NEEDLE", "i"),
            ("needle|pin", ""),
            ("n[aeiou]e[c-f]l.", ""),
            ("needle", "iu"),
            ("(?<=é-)needle", ""),
            ("[a-m]?needle", ""),
            ("(?<!-x)n[^]{5}", ""),
        ] {
            assert_eq!(
                run(pattern, flags, &text, 0),
                want,
                "/{pattern}/{flags} {n}"
            );
        }
        let end = text.len() as u32 - 40 - 1;
        assert_eq!(run("^.*$", "m", &text, 0), Some(vec![0, end]));
        assert_eq!(run("[^\\n]*?\\n", "u", &text, 0), Some(vec![0, end + 1]));
        assert_eq!(
            run(&format!("^[^n]{{0,{}}}", n + 3), "", &text, 0),
            Some(vec![0, n as u32 + 3])
        );
    }
}
