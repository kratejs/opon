//! Pattern syntax: ECMA-262 with Annex B, all early errors included.
//!
//! Groups are parsed with an explicit stack. Later passes recurse, so nesting
//! is limited to `MAX_DEPTH`.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Assertion, Groups, INFINITE, Node, Tree};
use crate::charset::{self, CharSet, MAX};
use crate::{Flags, RegexError, unicode};

const MAX_DEPTH: usize = 1000;
/// Beyond this many levels, a trie of class strings degrades to a list.
const MAX_STRINGS_DEPTH: usize = 100;
const MAX_GROUPS: u32 = 0xFFFF;

type Result<T> = std::result::Result<T, RegexError>;

#[derive(Clone, Copy)]
struct Modifiers {
    ignore_case: bool,
    multiline: bool,
    dot_all: bool,
}

enum OpenKind {
    Pattern,
    Plain,
    Capture(u32),
    Look { behind: bool, negated: bool },
}

/// A group whose closing parenthesis has not been seen.
struct Open {
    kind: OpenKind,
    /// Identifies this disjunction in the paths of named groups.
    id: u32,
    alternatives: Vec<Node>,
    terms: Vec<Node>,
    /// State to restore at the end.
    outer: Modifiers,
    outer_behind: bool,
    first_group: u32,
}

struct NamedGroup {
    index: u32,
    /// The (disjunction, alternative) pairs that enclose the group.
    path: Vec<(u32, u32)>,
}

enum Reference {
    Index(u32),
    Name(Vec<u16>, usize),
}

/// What one element of a character class denotes.
enum ClassAtom {
    Char(u32),
    Class(Contents),
}

/// The value of a (nested) class. Without `v`, `strings` stays empty.
#[derive(Default)]
struct Contents {
    chars: CharSet,
    /// Strings that are not exactly one character, case folded under `i`.
    strings: BTreeSet<Vec<u32>>,
    /// The static MayContainStrings of the specification.
    may_have_strings: bool,
}

impl From<CharSet> for Contents {
    fn from(chars: CharSet) -> Self {
        Contents {
            chars,
            ..Contents::default()
        }
    }
}

struct Parser<'a> {
    source: &'a [u16],
    at: usize,
    unicode: bool,
    sets: bool,
    modifiers: Modifiers,
    /// Inside a lookbehind, where string alternatives are matched backwards.
    behind: bool,
    open: Vec<Open>,
    disjunctions: u32,
    groups: u32,
    /// Capturing groups in the whole pattern, counted ahead of time because
    /// `\2` may precede group 2.
    total_groups: u32,
    has_names: bool,
    names: Vec<Vec<u16>>,
    named: BTreeMap<Vec<u16>, Vec<NamedGroup>>,
    references: Vec<Reference>,
}

pub fn parse(source: &[u16], flags: Flags) -> Result<Tree> {
    let mut p = Parser {
        source,
        at: 0,
        unicode: flags.unicode || flags.unicode_sets,
        sets: flags.unicode_sets,
        modifiers: Modifiers {
            ignore_case: flags.ignore_case,
            multiline: flags.multiline,
            dot_all: flags.dot_all,
        },
        behind: false,
        open: Vec::new(),
        disjunctions: 0,
        groups: 1,
        total_groups: 1,
        has_names: false,
        names: Vec::new(),
        named: BTreeMap::new(),
        references: Vec::new(),
    };
    p.scan_groups();
    let root = p.pattern()?;
    let mut references = Vec::with_capacity(p.references.len());
    for r in &p.references {
        references.push(match r {
            Reference::Index(i) => vec![*i],
            Reference::Name(name, offset) => match p.named.get(name) {
                Some(groups) => groups.iter().map(|g| g.index).collect(),
                None => return Err(error("Invalid named capture referenced", *offset)),
            },
        });
    }
    let named = &p.named;
    let names = p.names.into_iter();
    let names = names.map(|n| {
        let groups = named[&n].iter().map(|g| g.index).collect();
        (n, groups)
    });
    Ok(Tree {
        root,
        group_count: p.groups,
        names: names.collect(),
        references,
    })
}

fn error(message: &'static str, offset: usize) -> RegexError {
    RegexError { message, offset }
}

fn is(c: u8) -> u32 {
    u32::from(c)
}

/// One of `^$\.*+?()[]{}|/`.
fn is_syntax_char(c: u32) -> bool {
    u8::try_from(c).is_ok_and(|c| b"^$\\.*+?()[]{}|/".contains(&c))
}

fn digit_value(c: Option<u32>, radix: u32) -> Option<u32> {
    char::from_u32(c?)?.to_digit(radix)
}

impl Parser<'_> {
    fn fail<T>(&self, message: &'static str) -> Result<T> {
        Err(error(message, self.at))
    }

    /// The character at the cursor: a code point in Unicode mode, else a unit.
    fn peek(&self) -> Option<u32> {
        if self.unicode {
            unicode::code_point_at(self.source, self.at).map(|(c, _)| c)
        } else {
            self.source.get(self.at).map(|&u| u.into())
        }
    }

    /// The code unit `n` places after the cursor.
    fn unit(&self, n: usize) -> Option<u32> {
        self.source.get(self.at + n).map(|&u| u.into())
    }

    fn bump(&mut self) -> Option<u32> {
        let c = self.peek()?;
        self.at += if c > 0xFFFF { 2 } else { 1 };
        Some(c)
    }

    fn looking_at(&self, text: &str) -> bool {
        self.source[self.at..]
            .iter()
            .take(text.len())
            .copied()
            .eq(text.bytes().map(u16::from))
    }

    fn eat(&mut self, text: &str) -> bool {
        let found = self.looking_at(text);
        if found {
            self.at += text.len();
        }
        found
    }

    /// Counts capturing groups and looks for names without parsing.
    fn scan_groups(&mut self) {
        let unit = |i: usize| self.source.get(i).copied().map_or(0, u32::from);
        let mut in_class = false;
        let mut i = 0;
        while i < self.source.len() {
            match u8::try_from(self.source[i]).unwrap_or(0) {
                b'\\' => i += 1,
                b'[' => in_class = true,
                b']' => in_class = false,
                b'(' if !in_class => {
                    let named = unit(i + 1) == is(b'?')
                        && unit(i + 2) == is(b'<')
                        && unit(i + 3) != is(b'=')
                        && unit(i + 3) != is(b'!');
                    self.has_names |= named;
                    if named || unit(i + 1) != is(b'?') {
                        self.total_groups += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn push_open(&mut self, kind: OpenKind, first_group: u32) -> Result<()> {
        if self.open.len() >= MAX_DEPTH {
            return self.fail("Regular expression too large");
        }
        self.disjunctions += 1;
        let (id, outer, outer_behind) = (self.disjunctions, self.modifiers, self.behind);
        let (alternatives, terms) = (Vec::new(), Vec::new());
        self.open.push(Open {
            kind,
            id,
            alternatives,
            terms,
            outer,
            outer_behind,
            first_group,
        });
        Ok(())
    }

    fn push_term(&mut self, node: Node) {
        if let Some(open) = self.open.last_mut() {
            open.terms.push(node);
        }
    }

    fn pattern(&mut self) -> Result<Node> {
        self.push_open(OpenKind::Pattern, 1)?;
        loop {
            let first_group = self.groups;
            let start = self.at;
            let Some(c) = self.bump() else {
                return match self.open.pop() {
                    Some(open) if self.open.is_empty() => Ok(close(open)),
                    _ => self.fail("Unterminated group"),
                };
            };
            let ascii = u8::try_from(c).unwrap_or(0);
            let assertion = match ascii {
                b'|' => {
                    if let Some(open) = self.open.last_mut() {
                        let terms = std::mem::take(&mut open.terms);
                        open.alternatives.push(concat(terms));
                    }
                    continue;
                }
                b'(' => {
                    self.open_group()?;
                    continue;
                }
                b'^' if self.modifiers.multiline => Some(Assertion::LineStart),
                b'^' => Some(Assertion::InputStart),
                b'$' if self.modifiers.multiline => Some(Assertion::LineEnd),
                b'$' => Some(Assertion::InputEnd),
                b'\\' => self.escaped_assertion(),
                _ => None,
            };
            if let Some(assertion) = assertion {
                self.push_term(Node::Assert(assertion));
                continue;
            }
            let (node, first_group) = match ascii {
                b')' => {
                    if self.open.len() == 1 {
                        return Err(error("Unmatched ')'", start));
                    }
                    let Some(open) = self.open.pop() else {
                        continue;
                    };
                    self.modifiers = open.outer;
                    self.behind = open.outer_behind;
                    let first = open.first_group;
                    let groups = Groups {
                        first,
                        end: self.groups,
                    };
                    let node = match open.kind {
                        OpenKind::Capture(index) => Node::Capture {
                            index,
                            body: Box::new(close(open)),
                        },
                        OpenKind::Look { behind, negated } => {
                            let body = Box::new(close(open));
                            let node = Node::Look {
                                behind,
                                negated,
                                groups,
                                body,
                            };
                            if behind || self.unicode {
                                if self.at_quantifier() {
                                    return self.fail("Invalid quantifier");
                                }
                                if self.unicode && self.looking_at("{") {
                                    return self.fail("Incomplete quantifier");
                                }
                                self.push_term(node);
                                continue;
                            }
                            node
                        }
                        OpenKind::Plain | OpenKind::Pattern => close(open),
                    };
                    (node, first)
                }
                b'*' | b'+' | b'?' => return Err(error("Nothing to repeat", start)),
                b'{' => {
                    self.at = start;
                    if self.at_quantifier() {
                        return Err(error("Nothing to repeat", start));
                    }
                    if self.unicode {
                        return Err(error("Lone quantifier brackets", start));
                    }
                    self.at = start + 1;
                    (self.char_node(c), first_group)
                }
                b'}' | b']' if self.unicode => {
                    return Err(error("Lone quantifier brackets", start));
                }
                b'.' => {
                    let set = if self.modifiers.dot_all {
                        CharSet::all()
                    } else {
                        charset::line_terminators().complement()
                    };
                    (Node::Set(set), first_group)
                }
                b'[' => (self.class()?, first_group),
                b'\\' => (self.atom_escape()?, first_group),
                _ => (self.char_node(c), first_group),
            };
            let node = self.quantified(node, first_group)?;
            self.push_term(node);
        }
    }

    /// `\b`, `\B` and the buffer boundaries, after the backslash.
    fn escaped_assertion(&mut self) -> Option<Assertion> {
        let c = u8::try_from(self.unit(0)?).ok()?;
        let folding = self.unicode && self.modifiers.ignore_case;
        let assertion = match c {
            b'b' | b'B' => Assertion::WordBoundary {
                negated: c == b'B',
                folding,
            },
            b'A' if self.unicode => Assertion::InputStart,
            b'z' if self.unicode => Assertion::InputEnd,
            b'Z' if self.unicode => Assertion::InputEndOrFinalNewline,
            _ => return None,
        };
        self.at += 1;
        Some(assertion)
    }

    /// Handles what follows a `(`.
    fn open_group(&mut self) -> Result<()> {
        let first_group = self.groups;
        if !self.eat("?") {
            let index = self.new_group()?;
            return self.push_open(OpenKind::Capture(index), first_group);
        }
        for (text, behind, negated) in [
            ("=", false, false),
            ("!", false, true),
            ("<=", true, false),
            ("<!", true, true),
        ] {
            if self.eat(text) {
                self.push_open(OpenKind::Look { behind, negated }, first_group)?;
                self.behind = behind;
                return Ok(());
            }
        }
        if self.eat("<") {
            let index = self.new_group()?;
            let start = self.at;
            let name = self.group_name()?;
            let path = self
                .open
                .iter()
                .map(|o| (o.id, o.alternatives.len() as u32))
                .collect();
            let group = NamedGroup { index, path };
            let same = self.named.entry(name.clone()).or_default();
            // Two groups may share a name if some disjunction holds them in
            // different alternatives, so that at most one takes part.
            let exclusive = |other: &NamedGroup| {
                other
                    .path
                    .iter()
                    .zip(&group.path)
                    .any(|(a, b)| a.0 == b.0 && a.1 != b.1)
            };
            if !same.iter().all(exclusive) {
                return Err(error("Duplicate capture group name", start));
            }
            if same.is_empty() {
                self.names.push(name);
            }
            same.push(group);
            return self.push_open(OpenKind::Capture(index), first_group);
        }
        let modifiers = self.modifier_flags()?;
        self.push_open(OpenKind::Plain, first_group)?;
        self.modifiers = modifiers;
        Ok(())
    }

    fn new_group(&mut self) -> Result<u32> {
        if self.groups >= MAX_GROUPS {
            return self.fail("Too many captures");
        }
        self.groups += 1;
        Ok(self.groups - 1)
    }

    /// `:` or `ims-ims:`.
    fn modifier_flags(&mut self) -> Result<Modifiers> {
        let mut modifiers = self.modifiers;
        let mut seen = 0u8;
        let mut dash = false;
        loop {
            let c = self.unit(0).and_then(|c| u8::try_from(c).ok()).unwrap_or(0);
            let bit = match c {
                b':' => {
                    if dash && seen == 0 {
                        return self.fail("Invalid flag group");
                    }
                    self.at += 1;
                    return Ok(modifiers);
                }
                b'-' if dash => return self.fail("Multiple dashes in flag group"),
                b'-' => {
                    dash = true;
                    self.at += 1;
                    continue;
                }
                b'i' => 1,
                b'm' => 2,
                b's' => 4,
                _ => return self.fail("Invalid group"),
            };
            if seen & bit != 0 {
                return self.fail("Repeated flag in flag group");
            }
            seen |= bit;
            match c {
                b'i' => modifiers.ignore_case = !dash,
                b'm' => modifiers.multiline = !dash,
                _ => modifiers.dot_all = !dash,
            }
            self.at += 1;
        }
    }

    /// The rest of a group name, after `<`.
    fn group_name(&mut self) -> Result<Vec<u16>> {
        let mut name = Vec::new();
        let start = self.at;
        loop {
            // Names consist of code points even without `u`.
            let Some((mut c, len)) = unicode::code_point_at(self.source, self.at) else {
                return Err(error("Invalid capture group name", start));
            };
            self.at += len;
            if c == is(b'>') {
                if name.is_empty() {
                    return Err(error("Invalid capture group name", start));
                }
                return Ok(name);
            }
            if c == is(b'\\') {
                if !self.eat("u") {
                    return Err(error("Invalid capture group name", start));
                }
                match self.unicode_escape(true) {
                    Some(escaped) => c = escaped,
                    None => return Err(error("Invalid Unicode escape", start)),
                }
            }
            let ok = c == is(b'$')
                || c == is(b'_')
                || if name.is_empty() {
                    unicode::is_id_start(c)
                } else {
                    unicode::is_id_continue(c) || c == 0x200C || c == 0x200D
                };
            if !ok {
                return Err(error("Invalid capture group name", start));
            }
            unicode::push_code_point(&mut name, c);
        }
    }

    fn at_quantifier(&mut self) -> bool {
        match self.unit(0).and_then(|c| u8::try_from(c).ok()) {
            Some(b'*' | b'+' | b'?') => true,
            Some(b'{') => {
                let start = self.at;
                let found = !matches!(self.interval(), Ok(None));
                self.at = start;
                found
            }
            _ => false,
        }
    }

    /// Parses `{n}`, `{n,}` or `{n,m}` if there is one at the cursor.
    fn interval(&mut self) -> Result<Option<(u32, u32)>> {
        let start = self.at;
        if !self.eat("{") {
            return Ok(None);
        }
        let mut result = None;
        if let Some(min) = self.decimal() {
            let max = if !self.eat(",") {
                Some(min)
            } else {
                self.decimal()
            };
            if self.eat("}") {
                result = Some((min, max));
            }
        }
        let Some((min, max)) = result else {
            self.at = start;
            return Ok(None);
        };
        // Compared as digits, since both may exceed any integer type.
        let digits = |r: (usize, usize)| {
            let text = &self.source[r.0..r.1];
            let zeros = text.iter().take_while(|&&d| d == u16::from(b'0')).count();
            &text[zeros..]
        };
        let value = |r: (usize, usize)| {
            let number = digits(r).iter().fold(0u64, |v, &d| {
                (v * 10 + u64::from(d - u16::from(b'0'))).min(u64::from(INFINITE))
            });
            number as u32
        };
        if let Some(max) = max {
            let (a, b) = (digits(min), digits(max));
            if (b.len(), b) < (a.len(), a) {
                return Err(error("numbers out of order in {} quantifier", start));
            }
        }
        Ok(Some((value(min), max.map_or(INFINITE, value))))
    }

    /// Skips decimal digits; returns where they are.
    fn decimal(&mut self) -> Option<(usize, usize)> {
        let start = self.at;
        while digit_value(self.unit(0), 10).is_some() {
            self.at += 1;
        }
        (self.at > start).then_some((start, self.at))
    }

    fn quantified(&mut self, body: Node, first_group: u32) -> Result<Node> {
        let (min, max) = match self.unit(0).and_then(|c| u8::try_from(c).ok()) {
            Some(b'*') => (0, INFINITE),
            Some(b'+') => (1, INFINITE),
            Some(b'?') => (0, 1),
            Some(b'{') => match self.interval()? {
                Some(bounds) => {
                    // Step back onto the `}` that the code below skips.
                    self.at -= 1;
                    bounds
                }
                None if self.unicode => return self.fail("Incomplete quantifier"),
                None => return Ok(body),
            },
            _ => return Ok(body),
        };
        self.at += 1;
        let greedy = !self.eat("?");
        let groups = Groups {
            first: first_group,
            end: self.groups,
        };
        Ok(Node::Repeat {
            min,
            max,
            greedy,
            groups,
            body: Box::new(body),
        })
    }

    /// A node for one literal character under the current flags.
    fn char_node(&self, c: u32) -> Node {
        if self.modifiers.ignore_case {
            let mut others = unicode::case_equivalents(c, self.unicode);
            if let Some(other) = others.next() {
                let mask = c ^ other;
                if others.next().is_none() && mask.is_power_of_two() && c < 0x10000 {
                    return Node::Char { c: c | mask, mask };
                }
                return Node::Set(CharSet::single(c).close_over_case(self.unicode));
            }
        }
        Node::Char { c, mask: 0 }
    }

    /// Everything after a `\` outside a class that is not an assertion.
    fn atom_escape(&mut self) -> Result<Node> {
        let start = self.at - 1;
        let Some(c) = self.peek() else {
            return Err(error("\\ at end of pattern", start));
        };
        match u8::try_from(c).unwrap_or(0) {
            b'1'..=b'9' => {
                let digits = self.at;
                let mut n = 0u32;
                while let Some(d) = digit_value(self.unit(0), 10) {
                    n = (n * 10 + d).min(MAX_GROUPS + 1);
                    self.at += 1;
                }
                if n < self.total_groups {
                    return Ok(self.reference(Reference::Index(n)));
                }
                if self.unicode {
                    return Err(error("Invalid escape", start));
                }
                self.at = digits;
            }
            b'k' if self.unicode || self.has_names => {
                self.at += 1;
                if !self.eat("<") {
                    return Err(error("Invalid named reference", start));
                }
                let name = self.group_name()?;
                return Ok(self.reference(Reference::Name(name, start)));
            }
            _ => {}
        }
        match self.class_escape(false)? {
            ClassAtom::Char(c) => Ok(self.char_node(c)),
            ClassAtom::Class(contents) => Ok(self.contents_node(contents)),
        }
    }

    fn reference(&mut self, r: Reference) -> Node {
        self.references.push(r);
        let ignore_case = self.modifiers.ignore_case;
        Node::BackReference {
            target: self.references.len() - 1,
            ignore_case,
        }
    }

    /// The escapes that classes and atoms have in common, after the `\`.
    fn class_escape(&mut self, in_class: bool) -> Result<ClassAtom> {
        let start = self.at - 1;
        let Some(c) = self.bump() else {
            return Err(error("\\ at end of pattern", start));
        };
        let folding = self.unicode && self.modifiers.ignore_case;
        let ascii = u8::try_from(c).unwrap_or(0);
        let class = match ascii {
            b'd' | b'D' => charset::digits(),
            b's' | b'S' => charset::space(),
            b'w' | b'W' => charset::word(folding),
            b'p' | b'P' if self.unicode => {
                return self.property(ascii == b'P', in_class).map(ClassAtom::Class);
            }
            _ => return self.char_escape(c, in_class, start).map(ClassAtom::Char),
        };
        let mut class = if ascii.is_ascii_uppercase() {
            class.complement()
        } else {
            class
        };
        if self.modifiers.ignore_case && !in_class {
            class = class.close_over_case(self.unicode);
        }
        Ok(ClassAtom::Class(class.into()))
    }

    /// `\p` or `\P`, after the letter.
    fn property(&mut self, negated: bool, in_class: bool) -> Result<Contents> {
        let start = self.at - 2;
        let message = if in_class {
            "Invalid property name in character class"
        } else {
            "Invalid property name"
        };
        let invalid = error(message, start);
        if !self.eat("{") {
            return Err(invalid);
        }
        let rest = &self.source[self.at..];
        let Some(len) = rest.iter().position(|&u| u == u16::from(b'}')) else {
            return Err(invalid);
        };
        let Ok(text) = String::from_utf16(&rest[..len]) else {
            return Err(invalid);
        };
        self.at += len + 1;
        let (name, value) = match text.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (&text[..], None),
        };
        let folding = self.sets && self.modifiers.ignore_case;
        if let Some(ranges) = unicode::property(name, value) {
            let mut set = CharSet::from_ranges(ranges);
            // Under `v`, operands are folded before they are complemented.
            if folding {
                set = set.close_over_case(true);
            }
            if negated {
                set = set.complement();
            }
            if self.modifiers.ignore_case && !in_class && !folding {
                set = set.close_over_case(true);
            }
            return Ok(set.into());
        }
        if self.sets
            && !negated
            && value.is_none()
            && let Some(strings) = unicode::string_property(name)
        {
            let mut contents = Contents {
                may_have_strings: true,
                ..Contents::default()
            };
            self.add_strings(&mut contents, strings);
            return Ok(contents);
        }
        Err(invalid)
    }

    /// Adds strings to a `v` class; those of one character become characters.
    fn add_strings(&self, to: &mut Contents, strings: Vec<Vec<u32>>) {
        let ignore_case = self.modifiers.ignore_case;
        let mut singles = Vec::new();
        for mut s in strings {
            if let [c] = s[..] {
                singles.push((c, c));
                continue;
            }
            if ignore_case {
                s.iter_mut().for_each(|c| *c = unicode::fold_simple(*c));
            }
            to.strings.insert(s);
        }
        let mut singles = CharSet::from_ranges(singles);
        if ignore_case {
            singles = singles.close_over_case(true);
        }
        to.chars = to.chars.union(&singles);
    }

    /// An escape for a single character, `c` being the one after the `\`.
    fn char_escape(&mut self, c: u32, in_class: bool, start: usize) -> Result<u32> {
        let next = self.unit(0);
        Ok(match u8::try_from(c).unwrap_or(0) {
            b'b' if in_class => 8,
            b't' => 9,
            b'n' => 10,
            b'v' => 11,
            b'f' => 12,
            b'r' => 13,
            b'c' => {
                let letter = next.filter(|&n| {
                    char::from_u32(n).is_some_and(|n| {
                        n.is_ascii_alphabetic()
                            || in_class && !self.unicode && (n.is_ascii_digit() || n == '_')
                    })
                });
                match letter {
                    Some(n) => {
                        self.at += 1;
                        n & 0x1F
                    }
                    None if self.unicode => return Err(error("Invalid Unicode escape", start)),
                    None => {
                        // The backslash stands for itself; `c` is read again.
                        self.at -= 1;
                        is(b'\\')
                    }
                }
            }
            b'0' if digit_value(next, 10).is_none() => 0,
            b'0'..=b'9' if self.unicode => {
                let decimal = c == is(b'0') || in_class && c < is(b'8');
                let message = if decimal {
                    "Invalid decimal escape"
                } else {
                    "Invalid escape"
                };
                return Err(error(message, start));
            }
            // Legacy octal: at most three digits and at most 0o377.
            b'0'..=b'7' => {
                let mut v = c - is(b'0');
                for _ in 0..2 {
                    match digit_value(self.unit(0), 8) {
                        Some(d) if v * 8 + d <= 0o377 => v = v * 8 + d,
                        _ => break,
                    }
                    self.at += 1;
                }
                v
            }
            b'x' => {
                let (hi, lo) = (digit_value(next, 16), digit_value(self.unit(1), 16));
                match (hi, lo) {
                    (Some(hi), Some(lo)) => {
                        self.at += 2;
                        hi << 4 | lo
                    }
                    _ if self.unicode => return Err(error("Invalid escape", start)),
                    _ => c,
                }
            }
            b'u' => match self.unicode_escape(self.unicode) {
                Some(v) => v,
                None if self.unicode => return Err(error("Invalid Unicode escape", start)),
                None => c,
            },
            ascii => {
                let ok = if self.unicode {
                    is_syntax_char(c)
                        || in_class && ascii == b'-'
                        || in_class && self.sets && b"&!#%,:;<=>@`~".contains(&ascii)
                } else {
                    !(ascii == b'k' && self.has_names)
                };
                if !ok {
                    return Err(error("Invalid escape", start));
                }
                c
            }
        })
    }

    /// `XXXX`, and with `extended` also `{X...}` and surrogate pairs, after
    /// `\u`. Leaves the cursor alone if there is none.
    fn unicode_escape(&mut self, extended: bool) -> Option<u32> {
        let start = self.at;
        if extended && self.eat("{") {
            let mut v = 0;
            let digits = self.at;
            while let Some(d) = digit_value(self.unit(0), 16) {
                v = v << 4 | d;
                if v > MAX {
                    break;
                }
                self.at += 1;
            }
            if self.at > digits && self.eat("}") {
                return Some(v);
            }
            self.at = start;
            return None;
        }
        let four = |at: usize| {
            (0..4).try_fold(0, |v, i| {
                let unit = self.source.get(at + i).map(|&u| u.into());
                Some(v << 4 | digit_value(unit, 16)?)
            })
        };
        let v = four(self.at)?;
        self.at += 4;
        if extended && v & 0xFFFF_FC00 == 0xD800 && self.looking_at("\\u") {
            let low = (0..4).try_fold(0, |v, i| Some(v << 4 | digit_value(self.unit(2 + i), 16)?));
            if let Some(low) = low
                && low & 0xFFFF_FC00 == 0xDC00
            {
                self.at += 6;
                return Some(0x10000 + ((v & 0x3FF) << 10 | low & 0x3FF));
            }
        }
        Some(v)
    }

    /// A character class, after its `[`.
    fn class(&mut self) -> Result<Node> {
        if self.sets {
            let contents = self.class_sets(0)?;
            return Ok(self.contents_node(contents));
        }
        let negated = self.eat("^");
        let mut ranges = Vec::new();
        loop {
            match self.unit(0) {
                None => return self.fail("Unterminated character class"),
                Some(c) if c == is(b']') => break,
                _ => {}
            }
            let start = self.at;
            let low = self.class_atom()?;
            if self.unit(0) == Some(is(b'-')) && self.unit(1) != Some(is(b']')) {
                self.at += 1;
                if self.unit(0).is_none() {
                    return self.fail("Unterminated character class");
                }
                let high = self.class_atom()?;
                match (&low, &high) {
                    (&ClassAtom::Char(a), &ClassAtom::Char(b)) => {
                        if a > b {
                            return Err(error("Range out of order in character class", start));
                        }
                        ranges.push((a, b));
                        continue;
                    }
                    _ if self.unicode => return Err(error("Invalid character class", start)),
                    _ => ranges.push((is(b'-'), is(b'-'))),
                }
                add_atom(&mut ranges, &high);
            }
            add_atom(&mut ranges, &low);
        }
        self.at += 1;
        let mut set = CharSet::from_ranges(ranges);
        if self.modifiers.ignore_case {
            set = set.close_over_case(self.unicode);
        }
        if let (false, Some(c)) = (negated, set.as_single()) {
            return Ok(Node::Char { c, mask: 0 });
        }
        Ok(Node::Set(if negated { set.complement() } else { set }))
    }

    fn class_atom(&mut self) -> Result<ClassAtom> {
        if self.eat("\\") {
            return self.class_escape(true);
        }
        match self.bump() {
            Some(c) => Ok(ClassAtom::Char(c)),
            None => self.fail("Unterminated character class"),
        }
    }

    /// A class under `v`, after its `[`. Sets are kept closed under case
    /// equivalence; that makes the set operations agree with those on folded
    /// sets, which the specification uses.
    fn class_sets(&mut self, depth: usize) -> Result<Contents> {
        #[derive(PartialEq)]
        enum Mode {
            Start,
            /// One operand seen; an operator may follow.
            Single,
            Union,
            Intersection,
            Subtraction,
        }
        if self.open.len() + depth >= MAX_DEPTH {
            return self.fail("Regular expression too large");
        }
        let negated = self.eat("^");
        let mut mode = Mode::Start;
        let mut all = Contents::default();
        let mut ranges = Vec::new();
        loop {
            match self.unit(0) {
                None => return self.fail("Unterminated character class"),
                Some(c) if c == is(b']') => {
                    self.at += 1;
                    break;
                }
                _ => {}
            }
            let start = self.at;
            for (text, operator) in [("--", Mode::Subtraction), ("&&", Mode::Intersection)] {
                if mode != Mode::Start && self.eat(text) {
                    if mode == Mode::Single {
                        all.chars = all.chars.union(&self.closed(std::mem::take(&mut ranges)));
                        mode = operator;
                    } else if mode != operator {
                        return Err(error("Invalid set operation in character class", start));
                    }
                    if self.looking_at("&") {
                        return self.fail("Invalid character in character class");
                    }
                    break;
                }
            }
            let has_operator = self.at != start;
            if matches!(mode, Mode::Intersection | Mode::Subtraction) && !has_operator {
                return Err(error("Invalid set operation in character class", start));
            }
            let operand = self.class_operand(depth)?;
            if has_operator {
                let mut operand = match operand {
                    ClassAtom::Char(c) => self.closed(vec![(c, c)]).into(),
                    ClassAtom::Class(contents) => contents,
                };
                if mode == Mode::Intersection {
                    all.chars = all.chars.intersection(&operand.chars);
                    all.strings.retain(|s| operand.strings.contains(s));
                    all.may_have_strings &= operand.may_have_strings;
                } else {
                    all.chars = all.chars.difference(&operand.chars);
                    all.strings.retain(|s| !operand.strings.contains(s));
                }
                operand.strings.clear();
                continue;
            }
            mode = if mode == Mode::Start {
                Mode::Single
            } else {
                Mode::Union
            };
            let is_range = self.looking_at("-") && !self.looking_at("--");
            match operand {
                ClassAtom::Char(low) if is_range => {
                    self.at += 1;
                    if self.unit(0).is_none() {
                        return self.fail("Unterminated character class");
                    }
                    let ClassAtom::Char(high) = self.class_operand(depth)? else {
                        return Err(error("Invalid character class", start));
                    };
                    if low > high {
                        return Err(error("Range out of order in character class", start));
                    }
                    ranges.push((low, high));
                    mode = Mode::Union;
                }
                ClassAtom::Class(_) if is_range => {
                    return Err(error("Invalid character class", start));
                }
                ClassAtom::Char(c) => ranges.push((c, c)),
                ClassAtom::Class(mut contents) => {
                    all.chars = all.chars.union(&contents.chars);
                    all.strings.append(&mut contents.strings);
                    all.may_have_strings |= contents.may_have_strings;
                }
            }
        }
        all.chars = all.chars.union(&self.closed(ranges));
        if negated {
            if all.may_have_strings {
                return self.fail("Negated character class may contain strings");
            }
            all.chars = all.chars.complement();
        }
        Ok(all)
    }

    fn closed(&self, ranges: Vec<(u32, u32)>) -> CharSet {
        let set = CharSet::from_ranges(ranges);
        if self.modifiers.ignore_case {
            set.close_over_case(true)
        } else {
            set
        }
    }

    /// ClassSetOperand: a nested class, `\q{}`, a class escape, a character.
    fn class_operand(&mut self, depth: usize) -> Result<ClassAtom> {
        if self.eat("[") {
            return self.class_sets(depth + 1).map(ClassAtom::Class);
        }
        if self.eat("\\q") {
            return self.class_strings().map(ClassAtom::Class);
        }
        if self.looking_at("\\") {
            self.at += 1;
            return self.class_escape(true);
        }
        self.class_set_char().map(ClassAtom::Char)
    }

    /// ClassSetCharacter.
    fn class_set_char(&mut self) -> Result<u32> {
        if self.eat("\\") {
            let start = self.at - 1;
            return match self.bump() {
                Some(c) => self.char_escape(c, true, start),
                None => Err(error("\\ at end of pattern", start)),
            };
        }
        let Some(c) = self.peek() else {
            return self.fail("Unterminated character class");
        };
        if let Ok(c) = u8::try_from(c) {
            if b"&!#$%*+,.:;<=>?@^`~".contains(&c) && self.unit(1) == Some(c.into()) {
                return self.fail("Invalid set operation in character class");
            }
            if b"()[]{}/-\\|".contains(&c) {
                return self.fail("Invalid character in character class");
            }
        }
        self.bump();
        Ok(c)
    }

    /// `\q{a|bc}`, after the `q`.
    fn class_strings(&mut self) -> Result<Contents> {
        if !self.eat("{") {
            return Err(error("Invalid escape", self.at - 2));
        }
        let mut strings = Vec::new();
        let mut current = Vec::new();
        loop {
            let end = self.eat("}");
            if end || self.eat("|") {
                strings.push(std::mem::take(&mut current));
                if end {
                    break;
                }
                continue;
            }
            current.push(self.class_set_char()?);
        }
        let may_have_strings = strings.iter().any(|s| s.len() != 1);
        let mut contents = Contents {
            may_have_strings,
            ..Contents::default()
        };
        self.add_strings(&mut contents, strings);
        Ok(contents)
    }

    fn contents_node(&self, contents: Contents) -> Node {
        let Contents { chars, strings, .. } = contents;
        if strings.is_empty() {
            return Node::Set(chars);
        }
        let mut strings: Vec<Vec<u32>> = strings.into_iter().collect();
        if self.behind {
            strings.iter_mut().for_each(|s| s.reverse());
        }
        self.strings_node(&chars, strings, 0)
    }

    /// One string of a class; `s` is reversed inside a lookbehind.
    fn string_node(&self, s: &[u32]) -> Node {
        let mut chars: Vec<Node> = s
            .iter()
            .map(|&c| Node::Set(self.closed(vec![(c, c)])))
            .collect();
        if self.behind {
            chars.reverse();
        }
        concat(chars)
    }

    /// Alternatives for a set of strings, the longest match first.
    ///
    /// The strings that match at one place are prefixes of each other, so a
    /// trie that tries to continue before it accepts has the right order.
    /// First characters with equal continuations share a branch, which makes
    /// the emoji properties a few dozen branches instead of thousands.
    fn strings_node(&self, chars: &CharSet, mut strings: Vec<Vec<u32>>, depth: usize) -> Node {
        if chars.is_empty() && (strings.len() == 1 || depth > MAX_STRINGS_DEPTH) {
            strings.sort_by_key(|s| std::cmp::Reverse(s.len()));
            return alternate(strings.iter().map(|s| self.string_node(s)).collect());
        }
        let mut accepts = false;
        let mut tails: BTreeMap<u32, Vec<Vec<u32>>> = BTreeMap::new();
        for s in strings {
            match s.split_first() {
                Some((&c, tail)) => tails.entry(c).or_default().push(tail.to_vec()),
                None => accepts = true,
            }
        }
        let mut branches: BTreeMap<Vec<Vec<u32>>, Vec<(u32, u32)>> = BTreeMap::new();
        let mut single = Vec::new();
        for (c, mut tail) in tails {
            single.push((c, c));
            if chars.contains(c) {
                tail.push(Vec::new());
            }
            tail.sort_unstable();
            tail.dedup();
            branches.entry(tail).or_default().push((c, c));
        }
        let rest = chars.difference(&self.closed(single));
        let mut alternatives = Vec::with_capacity(branches.len() + 2);
        for (tail, firsts) in branches {
            let first = Node::Set(self.closed(firsts));
            let tail = self.strings_node(&CharSet::default(), tail, depth + 1);
            let pair = if self.behind {
                vec![tail, first]
            } else {
                vec![first, tail]
            };
            alternatives.push(concat(pair));
        }
        if !rest.is_empty() {
            alternatives.push(Node::Set(rest));
        }
        if accepts || alternatives.is_empty() {
            alternatives.push(Node::Empty);
        }
        alternate(alternatives)
    }
}

fn add_atom(ranges: &mut Vec<(u32, u32)>, atom: &ClassAtom) {
    match atom {
        ClassAtom::Char(c) => ranges.push((*c, *c)),
        ClassAtom::Class(contents) => ranges.extend_from_slice(contents.chars.ranges()),
    }
}

fn close(mut open: Open) -> Node {
    open.alternatives.push(concat(open.terms));
    alternate(open.alternatives)
}

fn concat(mut nodes: Vec<Node>) -> Node {
    match nodes.len() {
        0 => Node::Empty,
        1 => nodes.remove(0),
        _ if nodes
            .iter()
            .any(|n| matches!(n, Node::Empty | Node::Cat(_))) =>
        {
            let mut flat = Vec::with_capacity(nodes.len());
            for n in nodes {
                match n {
                    Node::Empty => {}
                    Node::Cat(inner) => flat.extend(inner),
                    n => flat.push(n),
                }
            }
            if flat.is_empty() {
                Node::Empty
            } else {
                Node::Cat(flat)
            }
        }
        _ => Node::Cat(nodes),
    }
}

/// Alternatives in order; neighbours that match one character are merged.
fn alternate(nodes: Vec<Node>) -> Node {
    if nodes.len() == 1 {
        return nodes.into_iter().next().unwrap_or(Node::Empty);
    }
    let set = |n: &Node| match n {
        Node::Set(set) => Some(set.clone()),
        Node::Char { c, mask: 0 } => Some(CharSet::single(*c)),
        Node::Char { c, mask } => {
            Some(CharSet::from_ranges(vec![(c & !mask, c & !mask), (*c, *c)]))
        }
        _ => None,
    };
    let mut out: Vec<Node> = Vec::with_capacity(nodes.len());
    let mut merged: Option<CharSet> = None;
    for n in nodes {
        match (set(&n), &mut merged) {
            (Some(s), Some(m)) => {
                *m = m.union(&s);
                if let Some(last) = out.last_mut() {
                    *last = Node::Set(m.clone());
                }
                continue;
            }
            (s, m) => *m = s,
        }
        out.push(n);
    }
    if out.len() == 1 {
        return out.remove(0);
    }
    Node::Alt(out)
}
