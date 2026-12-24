//! Machine code for regular expressions against the interpreter: patterns and
//! subjects from lists and from a generator. Subjects lie right before or right
//! behind a page that cannot be read.
//!
//! `OPON_RE_SEED` and `OPON_RE_ROUNDS` choose what the generator does.
#![cfg(any(
    all(target_arch = "x86_64", any(unix, windows)),
    all(target_arch = "aarch64", unix)
))]

use opon_regexp::native::{self, Compiler};
use opon_regexp::{ExecError, Flags, Input, Limits, Regex, Scratch, compile};
use std::ops::ControlFlow;

/// Two pages between two that cannot be read.
struct Fence(*mut u8);
const PAGE: usize = if cfg!(target_os = "macos") {
    16384
} else {
    4096
};
const ROOM: usize = 2 * PAGE;
impl Fence {
    #[cfg(windows)]
    fn new() -> Fence {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn VirtualAlloc(at: *mut u8, bytes: usize, kind: u32, access: u32) -> *mut u8;
        }
        const COMMIT: u32 = 0x1000;
        const RESERVE: u32 = 0x2000;
        const NO_ACCESS: u32 = 1;
        const READ_WRITE: u32 = 4;
        // SAFETY: new addresses, of which the middle gets memory.
        unsafe {
            let all = VirtualAlloc(std::ptr::null_mut(), ROOM + 2 * PAGE, RESERVE, NO_ACCESS);
            assert!(!all.is_null());
            let middle = VirtualAlloc(all.add(PAGE), ROOM, COMMIT, READ_WRITE);
            assert!(!middle.is_null());
            Fence(middle)
        }
    }
    #[cfg(unix)]
    fn new() -> Fence {
        // SAFETY: a new mapping, of which the middle becomes accessible.
        unsafe {
            let all = libc::mmap(
                std::ptr::null_mut(),
                ROOM + 2 * PAGE,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(all, libc::MAP_FAILED);
            let middle = all.cast::<u8>().add(PAGE);
            let access = libc::PROT_READ | libc::PROT_WRITE;
            assert_eq!(libc::mprotect(middle.cast(), ROOM, access), 0);
            Fence(middle)
        }
    }
    /// The units at the start, at the end, or `gap` before the end.
    fn put<T: Copy>(&self, text: &[T], place: usize) -> &[T] {
        let size = size_of_val(text);
        assert!(size <= ROOM);
        let offset = match place {
            0 => 0,
            1 => ROOM - size,
            // Across the middle.
            _ => (PAGE.saturating_sub(place * size_of::<T>())).min(ROOM - size),
        };
        // SAFETY: `offset + size <= ROOM`, and the offset is even.
        unsafe {
            let to = self.0.add(offset).cast::<T>();
            to.copy_from_nonoverlapping(text.as_ptr(), text.len());
            std::slice::from_raw_parts(to, text.len())
        }
    }
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
    fn pick<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }
}

type Answer = Result<Option<Vec<u32>>, ExecError>;

const MAX_POLLS: usize = 40;

/// Gives up after a while: what is left then cannot be compared.
fn limits(polls: &mut usize) -> impl FnMut() -> ControlFlow<()> {
    move || {
        *polls += 1;
        if *polls > MAX_POLLS {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

struct Checker<C> {
    compiler: C,
    fence: Fence,
    interpreted: Scratch,
    compiled: Scratch,
    refused: usize,
    compared: usize,
    matched: usize,
}

impl<C: Compiler> Checker<C> {
    fn check(&mut self, pattern: &str, flags: &str, subjects: &[Vec<u16>], places: &[usize]) {
        let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let parsed = Flags::parse(&units(flags)).expect("flags");
        let Ok(regex) = compile(&units(pattern), parsed) else {
            return;
        };
        let codes = [false, true].map(|wide| self.compiler.compile(&regex, wide));
        self.refused += codes.iter().filter(|c| c.is_none()).count();
        if codes.iter().any(Option::is_none) && std::env::var("OPON_RE_SHOW").is_ok() {
            eprintln!("refused: /{pattern}/{flags}");
        }
        for subject in subjects {
            let narrow: Option<Vec<u8>> = subject.iter().map(|&u| u8::try_from(u).ok()).collect();
            for (wide, code) in codes.iter().enumerate() {
                let Some(code) = code else { continue };
                for &place in places {
                    // Another mapping for the interpreter is not needed: it
                    // reads nothing but the subject.
                    let fence = std::mem::replace(&mut self.fence, Fence(std::ptr::null_mut()));
                    let input = if wide == 1 {
                        Some(Input::Utf16(fence.put(subject, place)))
                    } else {
                        narrow.as_ref().map(|n| Input::Latin1(fence.put(n, place)))
                    };
                    if let Some(input) = input {
                        self.compare(pattern, flags, &regex, code, input, subject.len());
                    }
                    self.fence = fence;
                }
            }
        }
    }

    fn compare(
        &mut self,
        pattern: &str,
        flags: &str,
        regex: &Regex,
        code: &native::Code,
        input: Input<'_>,
        len: usize,
    ) {
        for sticky in [false, true] {
            let mut all: Vec<u32> = Vec::new();
            let mut ends = true;
            // All matches in turn, as `match` with `g` does.
            let mut from = 0;
            while from <= len {
                let (mut a, mut b) = (0, 0);
                let mut poll = limits(&mut a);
                let mut limits_a = Limits {
                    interrupt: Some(&mut poll),
                    ..Limits::default()
                };
                let want: Answer = regex
                    .exec_sticky(input, from, sticky, &mut self.interpreted, &mut limits_a)
                    .map(|m| m.map(<[u32]>::to_vec));
                let mut poll = limits(&mut b);
                let mut limits_b = Limits {
                    interrupt: Some(&mut poll),
                    ..Limits::default()
                };
                let mut out = vec![77; regex.capture_count() * 2];
                // SAFETY: the code belongs to the expression and this width, and
                // there is room for all slots.
                let got = unsafe {
                    native::Session::new(
                        code,
                        regex,
                        input,
                        sticky,
                        &mut self.compiled,
                        &mut limits_b,
                    )
                    .and_then(|mut session| session.next(from, out.as_mut_ptr()))
                };
                let got: Answer = got.map(|m| m.then_some(out));
                if want.is_err() || got.is_err() {
                    // They count steps differently, and only the compiled
                    // one may be much faster.
                    assert!(
                        got.is_err() || want.is_err(),
                        "/{pattern}/{flags} never ends"
                    );
                    ends = false;
                    break;
                }
                self.compared += 1;
                assert_eq!(
                    want, got,
                    "/{pattern}/{flags} on {input:?} from {from}, sticky: {sticky}"
                );
                let Ok(Some(slots)) = got else { break };
                self.matched += 1;
                all.extend(&slots);
                // In a pair, a match can begin before `from`.
                let next = slots[1] as usize + usize::from(slots[0] == slots[1]);
                from = next.max(from + 1);
            }
            if !ends {
                return;
            }
            self.compare_all(pattern, flags, regex, code, input, sticky, &all);
            // From everywhere, also from inside a run or a pair.
            for from in (0..=len).step_by(1 + len / 40) {
                self.compare_from(pattern, flags, regex, code, input, sticky, from);
            }
        }
    }
}

impl<C: Compiler> Checker<C> {
    #[expect(clippy::too_many_arguments)]
    fn compare_from(
        &mut self,
        pattern: &str,
        flags: &str,
        regex: &Regex,
        code: &native::Code,
        input: Input<'_>,
        sticky: bool,
        from: usize,
    ) {
        let (mut a, mut b) = (0, 0);
        let mut poll = limits(&mut a);
        let mut limits_a = Limits {
            interrupt: Some(&mut poll),
            ..Limits::default()
        };
        let want: Answer = regex
            .exec_sticky(input, from, sticky, &mut self.interpreted, &mut limits_a)
            .map(|m| m.map(<[u32]>::to_vec));
        let mut poll = limits(&mut b);
        let mut limits_b = Limits {
            interrupt: Some(&mut poll),
            ..Limits::default()
        };
        let mut out = vec![77; regex.capture_count() * 2];
        // SAFETY: the code belongs to the expression and this width, and there is
        // room for all slots.
        let got = unsafe {
            native::Session::new(
                code,
                regex,
                input,
                sticky,
                &mut self.compiled,
                &mut limits_b,
            )
            .and_then(|mut session| session.next(from, out.as_mut_ptr()))
        };
        let got: Answer = got.map(|m| m.then_some(out));
        if want.is_ok() && got.is_ok() {
            self.compared += 1;
            assert_eq!(
                want, got,
                "/{pattern}/{flags} on {input:?} from {from} in the middle, sticky: {sticky}"
            );
        }
    }

    /// All matches in one session, against a loop with the interpreter.
    #[expect(clippy::too_many_arguments)]
    fn compare_all(
        &mut self,
        pattern: &str,
        flags: &str,
        regex: &Regex,
        code: &native::Code,
        input: Input<'_>,
        sticky: bool,
        steps: &[u32],
    ) {
        let slots = regex.capture_count() * 2;
        let mut want = Vec::new();
        let full = regex.flags().full_unicode();
        let mut from = 0;
        while let Ok(Some(m)) = regex.exec_sticky(
            input,
            from,
            sticky,
            &mut self.interpreted,
            &mut Limits::default(),
        ) {
            want.extend_from_slice(m);
            let (start, end) = (m[0] as usize, m[1] as usize);
            let pair = |s: &[u16]| {
                full && end + 1 < s.len()
                    && (0xD800..0xDC00).contains(&s[end])
                    && (0xDC00..0xE000).contains(&s[end + 1])
            };
            from = end
                + match input {
                    _ if start < end => 0,
                    Input::Utf16(s) if pair(s) => 2,
                    _ => 1,
                };
        }
        if !full {
            assert_eq!(want, steps);
        }
        let mut limits = Limits::default();
        // SAFETY: the code belongs to the expression and this width.
        let mut session = unsafe {
            native::Session::new(code, regex, input, sticky, &mut self.compiled, &mut limits)
        }
        .expect("short inputs");
        let (mut got, mut from) = (Vec::new(), Some(0));
        while let Some(at) = from {
            // In small portions.
            let most = got.len() + 3 * slots;
            from = session.all(at, &mut got, most).expect("no limits");
        }
        assert_eq!(want, got, "all of /{pattern}/{flags} on {input:?}");
    }
}

fn checker() -> Option<Checker<impl Compiler>> {
    Some(Checker {
        compiler: opon_jit::regexp_compiler()?,
        fence: Fence::new(),
        interpreted: Scratch::new(),
        compiled: Scratch::new(),
        refused: 0,
        compared: 0,
        matched: 0,
    })
}

/// A random pattern. Group 1 always exists, and `n` if `names`.
struct Generator<'r> {
    rng: &'r mut Rng,
    groups: usize,
    unicode: bool,
}

impl Generator<'_> {
    fn atom(&mut self, depth: usize) -> String {
        const PLAIN: &[&str] = &[
            "a",
            "b",
            "c",
            "ab",
            "abc",
            "foo",
            "bar",
            " ",
            "-",
            "1",
            "é",
            "x",
            "aaa",
            "abcdefgh",
            "ß",
            "я",
            "K",
            "s",
            "2024",
            "\\u{212a}",
            "\\xff",
        ];
        const CLASSES: &[&str] = &[
            ".",
            "\\w",
            "\\W",
            "\\d",
            "\\D",
            "\\s",
            "\\S",
            "[a-c]",
            "[^a-c]",
            "[ab1-3 ]",
            "[^\"\\\\]",
            "[a-zA-Z0-9_$]",
            "[^ ]",
            "[\\s\\S]",
            "[аб-я]",
            "[^]",
            "[a-fA-F0-9]",
            "[é-ÿ]",
            "[\\u0100-\\u2030]",
            "[xyz.@-]",
            "[^\\n]",
            "[\\u00ff-\\u0101]",
            "[aceg\\u0430\\u0432\\u0434\\u0436\\u4e00-\\u4e10]",
        ];
        const UNICODE: &[&str] = &[
            "\\p{L}",
            "\\p{Lu}",
            "\\P{L}",
            "\\u{1f600}",
            "[\\u{1f600}-\\u{1f64f}]",
            "[^\\u{1f600}]",
            "\\p{Script=Han}",
            "\\p{Emoji}",
            "[a\\u{10000}]",
            "[^a-z]",
            "\\ud83d",
        ];
        match self.rng.below(if depth == 0 { 9 } else { 15 }) {
            0..=3 => self.rng.pick(PLAIN).replace(
                "\\u{212a}",
                if self.unicode { "\\u{212a}" } else { "\\u212a" },
            ),
            4..=6 => {
                if self.unicode && self.rng.below(2) == 0 {
                    self.rng.pick(UNICODE).into()
                } else {
                    self.rng.pick(CLASSES).into()
                }
            }
            7 => self.rng.pick(&["\\b", "\\B", "^", "$", ""]).into(),
            8 if self.groups > 0 => format!("(?:\\{})", 1 + self.rng.below(self.groups)),
            9 | 10 if depth > 0 => {
                self.groups += 1;
                format!("({})", self.alternatives(depth - 1))
            }
            11 | 12 if depth > 0 => format!("(?:{})", self.alternatives(depth - 1)),
            13 | 14 if depth > 0 => {
                let kind = self.rng.pick(&["?=", "?!", "?<=", "?<!"]);
                format!("({kind}{})", self.alternatives(depth - 1))
            }
            _ => "a".into(),
        }
    }

    fn term(&mut self, depth: usize) -> String {
        let atom = self.atom(depth);
        let fixed = atom.is_empty()
            || atom.starts_with("(?=")
            || atom.starts_with("(?!")
            || atom.starts_with("(?<")
            || matches!(&atom[..], "\\b" | "\\B" | "^" | "$");
        if fixed || self.rng.below(5) < 2 {
            return atom;
        }
        // Only the last character of a longer text is repeated.
        let quantifier = self.rng.pick(&[
            "*", "+", "?", "*", "+", "{2}", "{1,3}", "{2,}", "{0,2}", "{3,9}", "{17}", "{9,20}",
            "{4,}",
        ]);
        let lazy = if self.rng.below(4) == 0 { "?" } else { "" };
        format!("{atom}{quantifier}{lazy}")
    }

    /// Something typical: what the search can skip starts by, a loop, and what
    /// decides about it. Also texts made for it, in which starts fail that lie in
    /// the same run as one that does not.
    fn typical(&mut self) -> (String, Vec<String>) {
        /// Expressions with texts for them, or with their letters.
        type Parts = &'static [(&'static str, &'static str)];
        const LOOPS: Parts = &[
            ("\\w+", "abc12_"),
            ("\\w+", "ab"),
            ("\\d+", "123"),
            ("\\d+", "12"),
            ("\\s+", " \t"),
            ("[a-c]+", "abc"),
            ("\\w*", "ab1"),
            ("\\s*", "  \n"),
            ("[^ ]+", "ab-,"),
            ("a+", "a"),
            ("[ab1-3 ]+", "ab 12"),
            ("\\S+?", "ab-"),
            ("\\w{2,}", "abc"),
            ("[^-]*", "ab ,"),
            (".+", "ab -"),
            ("[а-я]+", "яб"),
            ("\\w+", "яab"),
        ];
        const BETWEEN: Parts = &[
            ("", ""),
            (" ", " "),
            ("-", "-"),
            ("@", "@"),
            ("\\s", " "),
            ("\\s*", "  "),
            (",", ","),
            ("\\.", "."),
            ("x", "x"),
            ("[ -]", "-"),
            ("(?:, |@)", ", "),
            ("\\b", ""),
            ("(?=-)", "-"),
            ("=\"", "=\""),
        ];
        const REST: Parts = &[
            ("", ""),
            ("", ""),
            ("$", ""),
            ("\\b", ""),
            ("\\w+", "ab"),
            ("(\\w+)", "b1"),
            ("\\s*$", "  "),
            ("b", "b"),
            ("(?<=b)", ""),
            ("(?<!b)", ""),
            ("(?<=[a-c]{2})", ""),
            ("a?", "a"),
            ("[^a]", "-"),
        ];
        // Each of these makes the search skip starts in a way of its own.
        const BEFORE: Parts = &[
            ("", ""),
            ("", ""),
            ("", ""),
            ("\\b", ""),
            ("\\B", ""),
            ("(?<=a)", "a"),
            ("(?<!b)", "a"),
            ("(?<=foo)", "foo"),
            ("(?<=[ -])", "-"),
            ("foo", "foo"),
            ("a", "a"),
            ("(?:foo|bar|ab)", "bar"),
            ("(?:a|b)", "b"),
            ("^", ""),
            ("(?=\\w)", ""),
            ("[a-c]", "b"),
            ("(b)?", "b"),
        ];
        let of = |g: &mut Self, all: Parts| all[g.rng.below(all.len())];
        let (before, before_text) = of(self, BEFORE);
        let (body, letters) = of(self, LOOPS);
        let (between, between_text) = of(self, BETWEEN);
        let (rest, rest_text) = of(self, REST);
        let refers = self.rng.below(2) == 0;
        let first = match self.rng.below(4) {
            _ if refers => format!("({body})"),
            0 => body.to_string(),
            1 => format!("(?:({body}))"),
            _ => format!("({body})"),
        };
        // The group in front takes the first number.
        let reference = match refers {
            false => "",
            true if before == "(b)?" => self.rng.pick(&["(?:\\1)", "(?:\\2)", "(?:\\2)"]),
            true => "(?:\\1)",
        };
        let one = format!("{before}{first}{between}{reference}{rest}");
        let pattern = match self.rng.below(8) {
            0 => format!("^{}|{one}", self.rng.pick(&["\\s+", "a", "\\w*b", ""])),
            1 => format!("{one}|{}", of(self, LOOPS).0),
            _ => one,
        };
        let letters: Vec<char> = letters.chars().collect();
        let texts = (0..6)
            .map(|_| {
                let mut text = String::new();
                for _ in 0..1 + self.rng.below(3) {
                    text += self.rng.pick(&["", "", "-", " ", "b", "xa"]);
                    text += before_text;
                    let len = [1, 2, 3, 5, 18, 40][self.rng.below(6)];
                    let word: String = (0..len)
                        .map(|_| letters[self.rng.below(letters.len())])
                        .collect();
                    text += &word;
                    text += between_text;
                    // Mostly only the end of the word again.
                    let cut = self.rng.below(len.min(6) + 1);
                    text.extend(word.chars().skip(cut));
                    text += rest_text;
                    // What follows the loop also right after itself, and with
                    // hardly anything in between.
                    if self.rng.below(4) == 0 {
                        for _ in 0..1 + self.rng.below(3) {
                            text += between_text;
                            let some = self.rng.below(3);
                            text.extend((0..some).map(|_| letters[self.rng.below(letters.len())]));
                        }
                        text += between_text;
                    }
                }
                text
            })
            .collect();
        (pattern, texts)
    }

    fn sequence(&mut self, depth: usize) -> String {
        (0..1 + self.rng.below(4))
            .map(|_| self.term(depth))
            .collect()
    }

    fn alternatives(&mut self, depth: usize) -> String {
        let count = [1, 1, 1, 2, 2, 3, 5][self.rng.below(7)];
        let all: Vec<String> = (0..count).map(|_| self.sequence(depth)).collect();
        all.join("|")
    }
}

fn subject(rng: &mut Rng, wide: bool) -> Vec<u16> {
    const PIECES: &[&str] = &[
        "a",
        "b",
        "c",
        "ab",
        "abc",
        "aaaa",
        "foo",
        "bar",
        " ",
        "  ",
        "-",
        "1",
        "123",
        "é",
        "x",
        "\n",
        "\r\n",
        "\"",
        "\\",
        "ß",
        "K",
        "k",
        "S",
        "s",
        "2024",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "_",
        ".",
        "@",
        "foo bar",
        "ABC",
        "abcdefgh",
        "ÿ",
        "word word",
        "$",
    ];
    const WIDE: &[&str] = &[
        "я",
        "аб",
        "中文",
        "\u{2028}",
        "\u{17f}",
        "\u{212a}",
        "\u{1f600}",
        "\u{10000}",
        "Ā",
        "ābc",
        "\u{1f600}\u{1f601}",
        "\u{ffff}",
    ];
    let count = [0, 1, 2, 3, 5, 8, 13, 40][rng.below(8)];
    let mut out = Vec::new();
    for _ in 0..count {
        if rng.below(5) == 0 {
            // The end of a word again behind it.
            let word = rng.pick(&["abc", "aab", "123", "foo", "b2", "aaaa", "ab-ab", "яб"]);
            let word: Vec<u16> = word.encode_utf16().collect();
            if wide || word.iter().all(|&u| u < 256) {
                out.extend(&word);
                out.extend(rng.pick(&["", " ", "-", "@", ", ", "  "]).encode_utf16());
                out.extend(&word[rng.below(word.len())..]);
            }
        } else if wide && rng.below(3) == 0 {
            if rng.below(6) == 0 {
                // Half a pair.
                out.push([0xD83D, 0xDE00][rng.below(2)]);
            } else {
                out.extend(rng.pick(WIDE).encode_utf16());
            }
        } else {
            out.extend(rng.pick(PIECES).encode_utf16());
        }
    }
    out
}

#[test]
fn random_patterns() {
    let Some(mut checker) = checker() else { return };
    let number = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let seed = number("OPON_RE_SEED", 1);
    let rounds = number("OPON_RE_ROUNDS", 3000);
    for round in 0..rounds {
        let mut rng = Rng((seed << 32 | round).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..4 {
            rng.below(2);
        }
        let mut flags = String::new();
        for (flag, chance) in [("i", 4), ("m", 4), ("s", 6)] {
            if rng.below(chance) == 0 {
                flags += flag;
            }
        }
        let unicode = rng.below(3) == 0;
        if unicode {
            flags += if rng.below(4) == 0 { "v" } else { "u" };
        }
        let depth = rng.below(3);
        let is_typical = rng.below(2) == 0;
        let mut generator = Generator {
            rng: &mut rng,
            groups: 0,
            unicode,
        };
        let (pattern, texts) = if is_typical {
            generator.typical()
        } else {
            (generator.alternatives(depth), Vec::new())
        };
        let mut subjects: Vec<Vec<u16>> =
            texts.iter().map(|t| t.encode_utf16().collect()).collect();
        let others = if is_typical { 2 } else { 6 };
        subjects.extend((0..others).map(|i| subject(&mut rng, i % 2 == 1)));
        if std::env::var("OPON_RE_SHOW").is_ok() {
            eprintln!("{round}: /{pattern}/{flags}");
        }
        let place = 2 + rng.below(40);
        checker.check(&pattern, &flags, &subjects, &[0, 1, place]);
    }
    println!(
        "{} compared, {} matches, {} not compiled",
        checker.compared, checker.matched, checker.refused
    );
    assert!(checker.matched > 0 && checker.refused * 50 < rounds as usize);
}

/// Expressions as people write them, on texts that they are about, whole and in
/// parts, so that matches come to lie everywhere.
#[test]
fn familiar_patterns() {
    let Some(mut checker) = checker() else { return };
    const PATTERNS: &[(&str, &str)] = &[
        (r"(\w+) \1", ""),
        (r"\b(\w+)\s+\1\b", "i"),
        (r"(\d+)-\1", ""),
        (r"(\w+)@\1", ""),
        (r"(a+)b\1$", ""),
        (r"(\s+)x\1", ""),
        (r"^\s+|\s+$", ""),
        (r"\s+$", ""),
        (r"[^/]+$", ""),
        (r"\s*,\s*", ""),
        (r"\w*$", ""),
        (r"(\w+)@(\w+)\.com", ""),
        (r"(\w+)=([^&]*)", ""),
        (r"\d+(?=-)", ""),
        (r"(\d{4})-(\d{2})-(\d{2})", ""),
        (r"^(\w+) \[(\d+)-(\d+)-(\d+)\] (\w+): (.*)$", ""),
        (r"/\*[^*]*\*+(?:[^/*][^*]*\*+)*/", ""),
        (r#"(["'])(?:\\.|(?!\1).)*\1"#, ""),
        (r"\B(?=(\d{3})+(?!\d))", ""),
        (r"^[^\s@]+@[^\s@]+\.[^\s@]+$", ""),
        (r"<(\w+)[^>]*>.*?</\1>", "s"),
        (r"(?:^|\s)(\S+)\s+\1(?:\s|$)", ""),
        (r"[\s,;.]+", ""),
        (r"\p{Lu}\p{Ll}*", "u"),
        (r"(.)\1", ""),
        (r"(.+)\1", ""),
        (r"^(.+)\1$", ""),
    ];
    const TEXTS: &[&str] = &[
        "abc bc",
        "xabc bc abc",
        "1123-23 23",
        "xyab@ab a.b@example.com x_y@site.com",
        "aaaba aab",
        "   x  y x   ",
        "  some text  \t\n ",
        "/usr/local/lib/node.tar.gz",
        "a, b,c ,d , e,,",
        ",",
        "a=1&bb=22&ccc=333&d=",
        "tel 555-1234-99 on 2024-05-17",
        "1234567.891 1234567",
        "WARN [2024-01-10] user3: did thing=21 ok",
        "x /* a * b **/ y /***/ /* no",
        "",
        "say \"it's \\\"me\\\"\" 'now' \"no",
        "<b>x</b><i>y</b></i> <a href=1>z</a>",
        "the the cat cat",
        "Hello hello World world",
        "aabbccdd",
        "abcabc",
        "Élan Été été a\u{301}",
        "Привет привет Мир",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa aaa",
        "                                                                      x                    ",
    ];
    for (pattern, flags) in PATTERNS {
        for text in TEXTS {
            let units: Vec<u16> = text.encode_utf16().collect();
            let mut parts = vec![units.clone()];
            for cut in 1..units.len().min(24) {
                parts.push(units[cut..].to_vec());
                parts.push(units[..units.len() - cut].to_vec());
            }
            checker.check(pattern, flags, &parts, &[0, 1, 7]);
        }
    }
    assert!(checker.matched > 0 && checker.refused == 0);
}
