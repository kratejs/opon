//! Generates `src/unicode/tables.rs` from the Unicode Character Database.
//!
//!     cargo run --example gen_tables -- <ucd-dir> crates/opon-regexp/src/unicode/tables.rs
//!
//! `<ucd-dir>` holds, flat, these files of one Unicode version: UnicodeData,
//! SpecialCasing, CaseFolding, DerivedCoreProperties, PropList, Scripts,
//! ScriptExtensions, PropertyValueAliases, DerivedNormalizationProps,
//! DerivedBinaryProperties, emoji-data, emoji-sequences, emoji-zwj-sequences.
//! The version must be the one test262's property-escapes tests assert.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

const MAX: u32 = 0x10FFFF;

/// The binary properties ECMA-262 lists, with their aliases.
const BINARY: &[(&str, &str)] = &[
    ("ASCII", ""),
    ("ASCII_Hex_Digit", "AHex"),
    ("Alphabetic", "Alpha"),
    ("Any", ""),
    ("Assigned", ""),
    ("Bidi_Control", "Bidi_C"),
    ("Bidi_Mirrored", "Bidi_M"),
    ("Case_Ignorable", "CI"),
    ("Cased", ""),
    ("Changes_When_Casefolded", "CWCF"),
    ("Changes_When_Casemapped", "CWCM"),
    ("Changes_When_Lowercased", "CWL"),
    ("Changes_When_NFKC_Casefolded", "CWKCF"),
    ("Changes_When_Titlecased", "CWT"),
    ("Changes_When_Uppercased", "CWU"),
    ("Dash", ""),
    ("Default_Ignorable_Code_Point", "DI"),
    ("Deprecated", "Dep"),
    ("Diacritic", "Dia"),
    ("Emoji", ""),
    ("Emoji_Component", "EComp"),
    ("Emoji_Modifier", "EMod"),
    ("Emoji_Modifier_Base", "EBase"),
    ("Emoji_Presentation", "EPres"),
    ("Extended_Pictographic", "ExtPict"),
    ("Extender", "Ext"),
    ("Grapheme_Base", "Gr_Base"),
    ("Grapheme_Extend", "Gr_Ext"),
    ("Hex_Digit", "Hex"),
    ("IDS_Binary_Operator", "IDSB"),
    ("IDS_Trinary_Operator", "IDST"),
    ("ID_Continue", "IDC"),
    ("ID_Start", "IDS"),
    ("Ideographic", "Ideo"),
    ("Join_Control", "Join_C"),
    ("Logical_Order_Exception", "LOE"),
    ("Lowercase", "Lower"),
    ("Math", ""),
    ("Noncharacter_Code_Point", "NChar"),
    ("Pattern_Syntax", "Pat_Syn"),
    ("Pattern_White_Space", "Pat_WS"),
    ("Quotation_Mark", "QMark"),
    ("Radical", ""),
    ("Regional_Indicator", "RI"),
    ("Sentence_Terminal", "STerm"),
    ("Soft_Dotted", "SD"),
    ("Terminal_Punctuation", "Term"),
    ("Unified_Ideograph", "UIdeo"),
    ("Uppercase", "Upper"),
    ("Variation_Selector", "VS"),
    ("White_Space", "space"),
    ("XID_Continue", "XIDC"),
    ("XID_Start", "XIDS"),
];

const STRING_PROPERTIES: &[&str] = &[
    "Basic_Emoji",
    "Emoji_Keycap_Sequence",
    "RGI_Emoji_Flag_Sequence",
    "RGI_Emoji_Modifier_Sequence",
    "RGI_Emoji_Tag_Sequence",
    "RGI_Emoji_ZWJ_Sequence",
];

type Set = BTreeSet<u32>;

fn hex(s: &str) -> u32 {
    u32::from_str_radix(s.trim(), 16).expect("hex code point")
}

fn hexes(s: &str) -> Vec<u32> {
    s.split_whitespace().map(hex).collect()
}

/// The `;`-separated fields of every data line, comments removed.
fn lines(dir: &Path, name: &str) -> Vec<Vec<String>> {
    let path = dir.join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.lines()
        .map(|l| l.split('#').next().unwrap().trim())
        .filter(|l| !l.is_empty())
        .map(|l| l.split(';').map(|f| f.trim().to_string()).collect())
        .collect()
}

fn range(s: &str) -> (u32, u32) {
    match s.split_once("..") {
        Some((a, b)) => (hex(a), hex(b)),
        None => (hex(s), hex(s)),
    }
}

fn ranges(set: &Set) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &c in set {
        match out.last_mut() {
            Some(last) if last.1 + 1 == c => last.1 = c,
            _ => out.push((c, c)),
        }
    }
    out
}

fn varint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Deduplicating store of range lists, each a run of (gap, length - 1).
#[derive(Default)]
struct Blob {
    bytes: Vec<u8>,
    seen: BTreeMap<Vec<u8>, (u32, u32)>,
}

impl Blob {
    fn add(&mut self, set: &Set) -> (u32, u32) {
        let mut enc = Vec::new();
        let mut next = 0;
        for (a, b) in ranges(set) {
            varint(&mut enc, a - next);
            varint(&mut enc, b - a);
            next = b + 1;
        }
        if let Some(&at) = self.seen.get(&enc) {
            return at;
        }
        let at = (
            self.bytes.len() as u32,
            (self.bytes.len() + enc.len()) as u32,
        );
        self.bytes.extend_from_slice(&enc);
        self.seen.insert(enc, at);
        at
    }
}

fn bytes_literal(out: &mut String, name: &str, doc: &str, bytes: &[u8]) {
    writeln!(
        out,
        "/// {doc}\npub static {name}: [u8; {}] = *b\"\\",
        bytes.len()
    )
    .unwrap();
    for chunk in bytes.chunks(24) {
        for b in chunk {
            write!(out, "\\x{b:02x}").unwrap();
        }
        out.push_str("\\\n");
    }
    out.push_str("\";\n\n");
}

/// Compresses a map into runs with a constant delta and a stride of 1 or 2.
/// Stride 0 marks a run of neighbours that map to each other: the characters
/// at even offsets add the delta (always 1), the others subtract it.
fn case_ranges(map: &BTreeMap<u32, u32>) -> Vec<(u32, u32, u32, i32)> {
    let mut out: Vec<(u32, u32, u32, i32)> = Vec::new();
    for (&c, &to) in map {
        let delta = to as i32 - c as i32;
        if delta == -1 && out.last().is_some_and(|r| r.1 == c && r.2 == 0) {
            continue;
        }
        if delta == 1 && map.get(&to) == Some(&c) {
            match out.last_mut() {
                Some(r) if r.2 == 0 && r.1 + 1 == c => r.1 = to,
                _ => out.push((c, to, 0, 1)),
            }
            continue;
        }
        if let Some(r) = out.last_mut()
            && r.3 == delta
            && r.2 != 0
        {
            let step = c - r.1;
            if (r.0 == r.1 && step <= 2) || step == r.2 {
                r.1 = c;
                r.2 = step;
                continue;
            }
        }
        out.push((c, c, 1, delta));
    }
    out
}

fn emit_case(out: &mut String, name: &str, doc: &str, map: &BTreeMap<u32, u32>) {
    let rs = case_ranges(map);
    writeln!(
        out,
        "/// {doc}\npub static {name}: [CaseRange; {}] = [",
        rs.len()
    )
    .unwrap();
    for (a, b, stride, delta) in rs {
        writeln!(
            out,
            "    CaseRange::new({a:#x}, {b:#x}, {stride}, {delta}),"
        )
        .unwrap();
    }
    out.push_str("];\n\n");
}

fn emit_trie(out: &mut String, name: &str, doc: &str, set: &Set) {
    let last = *set.last().unwrap() >> 8;
    let mut pages: Vec<[u64; 4]> = vec![[0; 4]];
    let mut index = Vec::new();
    for p in 0..=last {
        let mut page = [0u64; 4];
        for i in 0..256 {
            if set.contains(&(p << 8 | i)) {
                page[i as usize >> 6] |= 1 << (i & 63);
            }
        }
        let at = pages.iter().position(|q| *q == page).unwrap_or_else(|| {
            pages.push(page);
            pages.len() - 1
        });
        index.push(u8::try_from(at).expect("more than 256 distinct pages"));
    }
    writeln!(
        out,
        "/// {doc}\npub static {name}: Trie = Trie {{\n    index: b\"\\"
    )
    .unwrap();
    for chunk in index.chunks(24) {
        for b in chunk {
            write!(out, "\\x{b:02x}").unwrap();
        }
        out.push_str("\\\n");
    }
    out.push_str("\",\n    pages: &[\n");
    for p in &pages {
        writeln!(
            out,
            "        [{:#x}, {:#x}, {:#x}, {:#x}],",
            p[0], p[1], p[2], p[3]
        )
        .unwrap();
    }
    out.push_str("    ],\n};\n\n");
}

/// Maps each member of a class of case-equivalent characters to the next one,
/// cyclically, so a class can be walked from any member.
fn orbits(canon: impl Fn(u32) -> u32, max: u32) -> BTreeMap<u32, u32> {
    let mut classes: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for c in 0..=max {
        let k = canon(c);
        if k != c {
            let v = classes.entry(k).or_insert_with(|| vec![k]);
            v.push(c);
        }
    }
    let mut next = BTreeMap::new();
    for v in classes.values_mut() {
        v.sort_unstable();
        v.dedup();
        for (i, &c) in v.iter().enumerate() {
            next.insert(c, v[(i + 1) % v.len()]);
        }
    }
    next
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, dir, target] = &args[..] else {
        panic!("usage: gen_tables <ucd-dir> <output.rs>");
    };
    let dir = Path::new(dir);
    let mut out = String::from(
        "//! Generated by `examples/gen_tables.rs`; do not edit.\n\n\
         use super::{CaseRange, Trie};\n\n",
    );

    let head = std::fs::read_to_string(dir.join("PropList.txt")).unwrap();
    let version = head
        .lines()
        .next()
        .unwrap()
        .trim_start_matches("# PropList-")
        .trim_end_matches(".txt");
    writeln!(
        out,
        "/// The Unicode version of every table here.\npub const VERSION: &str = \"{version}\";\n"
    )
    .unwrap();

    // UnicodeData: categories, combining classes, simple case, decompositions.
    let mut gc: BTreeMap<String, Set> = BTreeMap::new();
    let mut ccc: BTreeMap<u32, u8> = BTreeMap::new();
    let (mut upper, mut lower) = (BTreeMap::new(), BTreeMap::new());
    let mut decomp: BTreeMap<u32, (bool, Vec<u32>)> = BTreeMap::new();
    let mut assigned = Set::new();
    let mut first = None;
    for f in lines(dir, "UnicodeData.txt") {
        let c = hex(&f[0]);
        if f[1].ends_with("First>") {
            first = Some(c);
            continue;
        }
        for c in first.take().unwrap_or(c)..=c {
            gc.entry(f[2].clone()).or_default().insert(c);
            assigned.insert(c);
        }
        let class: u8 = f[3].parse().unwrap();
        if class != 0 {
            ccc.insert(c, class);
        }
        if !f[5].is_empty() {
            let (compat, map) = match f[5].split_once("> ") {
                Some((_, map)) => (true, map),
                None => (false, &f[5][..]),
            };
            decomp.insert(c, (compat, hexes(map)));
        }
        if !f[12].is_empty() {
            upper.insert(c, hex(&f[12]));
        }
        if !f[13].is_empty() {
            lower.insert(c, hex(&f[13]));
        }
    }
    let all: Set = (0..=MAX).collect();
    gc.insert("Cn".into(), all.difference(&assigned).copied().collect());
    for (name, parts) in [
        ("C", "Cc Cf Cn Co Cs"),
        ("L", "Ll Lm Lo Lt Lu"),
        ("LC", "Ll Lt Lu"),
        ("M", "Mc Me Mn"),
        ("N", "Nd Nl No"),
        ("P", "Pc Pd Pe Pf Pi Po Ps"),
        ("S", "Sc Sk Sm So"),
        ("Z", "Zl Zp Zs"),
    ] {
        let u = parts
            .split(' ')
            .flat_map(|p| gc[p].iter().copied())
            .collect();
        gc.insert(name.into(), u);
    }

    let mut props: BTreeMap<String, Set> = BTreeMap::new();
    for file in [
        "DerivedCoreProperties.txt",
        "PropList.txt",
        "DerivedBinaryProperties.txt",
        "emoji-data.txt",
        "DerivedNormalizationProps.txt",
    ] {
        for f in lines(dir, file) {
            if f.len() == 2 {
                let (a, b) = range(&f[0]);
                props.entry(f[1].clone()).or_default().extend(a..=b);
            }
        }
    }
    props.insert("Any".into(), all.clone());
    props.insert("ASCII".into(), (0..0x80).collect());
    props.insert("Assigned".into(), assigned);

    let mut aliases: BTreeMap<&str, Vec<Vec<String>>> = BTreeMap::new();
    for mut f in lines(dir, "PropertyValueAliases.txt") {
        for key in ["gc", "sc"] {
            if f[0] == key {
                aliases.entry(key).or_default().push(f.split_off(1));
                break;
            }
        }
    }

    let mut sc: BTreeMap<String, Set> = BTreeMap::new();
    let mut listed = Set::new();
    for f in lines(dir, "Scripts.txt") {
        let (a, b) = range(&f[0]);
        sc.entry(f[1].clone()).or_default().extend(a..=b);
        listed.extend(a..=b);
    }
    sc.insert("Unknown".into(), all.difference(&listed).copied().collect());
    let mut scx = sc.clone();
    for f in lines(dir, "ScriptExtensions.txt") {
        let (a, b) = range(&f[0]);
        for c in a..=b {
            for set in scx.values_mut() {
                set.remove(&c);
            }
        }
        for short in f[1].split_whitespace() {
            let long = &aliases["sc"].iter().find(|v| v[0] == short).unwrap()[1];
            scx.get_mut(long).unwrap().extend(a..=b);
        }
    }

    let mut blob = Blob::default();
    let mut emit_names = |out: &mut String, name: &str, doc: &str, rows: Vec<(String, &Set)>| {
        let mut rows: Vec<_> = rows.into_iter().map(|(n, s)| (n, blob.add(s))).collect();
        rows.sort();
        rows.dedup();
        writeln!(
            out,
            "/// {doc}\npub static {name}: [(&str, u32, u32); {}] = [",
            rows.len()
        )
        .unwrap();
        for (n, (a, b)) in rows {
            writeln!(out, "    ({n:?}, {a}, {b}),").unwrap();
        }
        out.push_str("];\n\n");
    };
    let rows = BINARY
        .iter()
        .flat_map(|(long, short)| {
            let set = props
                .get(*long)
                .unwrap_or_else(|| panic!("no data for {long}"));
            [long, short]
                .into_iter()
                .filter(|n| !n.is_empty())
                .map(move |n| (n.to_string(), set))
        })
        .collect();
    emit_names(
        &mut out,
        "BINARY",
        "Binary properties by name: a slice of `RANGES`.",
        rows,
    );
    let rows = aliases["gc"]
        .iter()
        .flat_map(|v| v.iter().map(|n| (n.clone(), &gc[&v[0]])))
        .collect();
    emit_names(
        &mut out,
        "GENERAL_CATEGORY",
        "General_Category values by name.",
        rows,
    );
    // Script values without a character (Katakana_Or_Hiragana) are not in Scripts.txt.
    let named = |sets: &'static BTreeMap<String, Set>| -> Vec<(String, &'static Set)> {
        aliases["sc"]
            .iter()
            .filter_map(|v| sets.get(&v[1]).map(|s| (v, s)))
            .flat_map(|(v, s)| v.iter().map(move |n| (n.clone(), s)))
            .collect()
    };
    let (sc, scx): (&'static _, &'static _) = (Box::leak(Box::new(sc)), Box::leak(Box::new(scx)));
    emit_names(&mut out, "SCRIPT", "Script values by name.", named(sc));
    emit_names(
        &mut out,
        "SCRIPT_EXTENSIONS",
        "Script_Extensions values by name.",
        named(scx),
    );
    bytes_literal(
        &mut out,
        "RANGES",
        "Range lists: LEB128 pairs of (gap since the last range, length - 1).",
        &blob.bytes,
    );

    for (name, prop) in [
        ("ID_START", "ID_Start"),
        ("ID_CONTINUE", "ID_Continue"),
        ("CASED", "Cased"),
        ("CASE_IGNORABLE", "Case_Ignorable"),
    ] {
        emit_trie(
            &mut out,
            name,
            &format!("The {prop} property, for constant-time lookup."),
            &props[prop],
        );
    }

    // Properties of strings, front-coded in UTF-8 order.
    let mut strings: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for file in ["emoji-sequences.txt", "emoji-zwj-sequences.txt"] {
        for f in lines(dir, file) {
            let set = strings.entry(f[1].clone()).or_default();
            if f[0].contains("..") {
                let (a, b) = range(&f[0]);
                set.extend((a..=b).map(|c| char::from_u32(c).unwrap().to_string()));
            } else {
                set.insert(
                    hexes(&f[0])
                        .into_iter()
                        .map(|c| char::from_u32(c).unwrap())
                        .collect(),
                );
            }
        }
    }
    let mut bytes = Vec::new();
    writeln!(out, "/// Properties of strings by name: a slice of `STRINGS`.\npub static STRING_PROPERTIES: [(&str, u32, u32); {}] = [", STRING_PROPERTIES.len()).unwrap();
    for name in STRING_PROPERTIES {
        let start = bytes.len();
        let mut prev: &[u8] = b"";
        for s in &strings[*name] {
            let s = s.as_bytes();
            let shared = s.iter().zip(prev).take_while(|(a, b)| a == b).count();
            bytes.push(shared as u8);
            bytes.push((s.len() - shared) as u8);
            bytes.extend_from_slice(&s[shared..]);
            prev = s;
        }
        writeln!(out, "    ({name:?}, {start}, {}),", bytes.len()).unwrap();
    }
    out.push_str("];\n\n");
    bytes_literal(
        &mut out,
        "STRINGS",
        "UTF-8 strings: (bytes shared with the previous one, bytes added, those bytes).",
        &bytes,
    );

    // Case.
    let mut fold = BTreeMap::new();
    for f in lines(dir, "CaseFolding.txt") {
        if f[1] == "C" || f[1] == "S" {
            fold.insert(hex(&f[0]), hex(&f[2]));
        }
    }
    let mut special_upper: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for f in lines(dir, "SpecialCasing.txt") {
        // A fifth field is a condition; those need context or a locale.
        if f.len() > 5 && !f[4].is_empty() {
            continue;
        }
        let (c, up) = (hex(&f[0]), hexes(&f[3]));
        if up != [upper.get(&c).copied().unwrap_or(c)] {
            special_upper.insert(c, up);
        }
        let low = hexes(&f[1]);
        assert!(
            c == 0x130 || low == [lower.get(&c).copied().unwrap_or(c)],
            "{c:x} has a special lowercase"
        );
    }
    emit_case(&mut out, "UPPER", "Simple uppercase mappings.", &upper);
    emit_case(&mut out, "LOWER", "Simple lowercase mappings.", &lower);
    emit_case(
        &mut out,
        "FOLD",
        "Simple case folding (CaseFolding statuses C and S).",
        &fold,
    );
    let canon = |c: u32| {
        if special_upper.contains_key(&c) {
            return c;
        }
        let u = upper.get(&c).copied().unwrap_or(c);
        if u > 0xFFFF || (c >= 0x80 && u < 0x80) {
            c
        } else {
            u
        }
    };
    emit_case(
        &mut out,
        "ORBIT_UNIT",
        "Next code unit with the same Canonicalize result without `u` or `v`.",
        &orbits(canon, 0xFFFF),
    );
    emit_case(
        &mut out,
        "ORBIT_FOLD",
        "Next code point with the same simple case folding.",
        &orbits(|c| fold.get(&c).copied().unwrap_or(c), MAX),
    );
    writeln!(out, "/// Full uppercase mappings that differ from `UPPER`, zero padded.\npub static SPECIAL_UPPER: [(u16, [u16; 3]); {}] = [", special_upper.len()).unwrap();
    for (c, up) in &special_upper {
        let at = |i: usize| up.get(i).copied().unwrap_or(0);
        writeln!(
            out,
            "    ({c:#x}, [{:#x}, {:#x}, {:#x}]),",
            at(0),
            at(1),
            at(2)
        )
        .unwrap();
    }
    out.push_str("];\n\n");

    // Normalisation. Decompositions are stored fully expanded.
    fn expand(map: &BTreeMap<u32, (bool, Vec<u32>)>, compat: bool, c: u32, to: &mut Vec<u32>) {
        match map.get(&c) {
            Some((k, seq)) if compat || !k => seq.iter().for_each(|&c| expand(map, compat, c, to)),
            _ => to.push(c),
        }
    }
    let mut pool: Vec<u32> = Vec::new();
    let mut tables = [Vec::new(), Vec::new()];
    for &c in decomp.keys() {
        let (mut canonical, mut compat) = (Vec::new(), Vec::new());
        expand(&decomp, false, c, &mut canonical);
        expand(&decomp, true, c, &mut compat);
        for (table, seq, wanted) in [
            (0, &canonical, canonical != [c]),
            (1, &compat, compat != canonical),
        ] {
            if wanted {
                let at = pool
                    .windows(seq.len())
                    .position(|w| w == &seq[..])
                    .unwrap_or_else(|| {
                        pool.extend(seq);
                        pool.len() - seq.len()
                    });
                assert!(at < 1 << 16 && seq.len() < 32);
                tables[table].push((c, at, seq.len()));
            }
        }
    }
    for (name, doc, table) in [
        (
            "DECOMPOSE",
            "Full canonical decompositions: (code point, offset into `DECOMPOSED`, length).",
            &tables[0],
        ),
        (
            "DECOMPOSE_COMPAT",
            "Full compatibility decompositions where they differ from `DECOMPOSE`.",
            &tables[1],
        ),
    ] {
        writeln!(
            out,
            "/// {doc}\npub static {name}: [(u32, u16, u8); {}] = [",
            table.len()
        )
        .unwrap();
        for (c, at, len) in table {
            writeln!(out, "    ({c:#x}, {at}, {len}),").unwrap();
        }
        out.push_str("];\n\n");
    }
    writeln!(
        out,
        "/// Code points of all decompositions.\npub static DECOMPOSED: [u32; {}] = [",
        pool.len()
    )
    .unwrap();
    for chunk in pool.chunks(10) {
        let row: Vec<String> = chunk.iter().map(|c| format!("{c:#x}")).collect();
        writeln!(out, "    {},", row.join(", ")).unwrap();
    }
    out.push_str("];\n\n");
    let excluded = &props["Full_Composition_Exclusion"];
    let mut compose: Vec<(u32, u32, u32)> = decomp
        .iter()
        .filter(|(c, (compat, seq))| !compat && seq.len() == 2 && !excluded.contains(c))
        .map(|(&c, (_, seq))| (seq[0], seq[1], c))
        .collect();
    compose.sort_unstable();
    writeln!(out, "/// Primary composites: (first, second, composite), sorted.\npub static COMPOSE: [(u32, u32, u32); {}] = [", compose.len()).unwrap();
    for (a, b, c) in compose {
        writeln!(out, "    ({a:#x}, {b:#x}, {c:#x}),").unwrap();
    }
    out.push_str("];\n\n");
    let mut runs: Vec<(u32, u32, u8)> = Vec::new();
    for (&c, &class) in &ccc {
        match runs.last_mut() {
            Some(r) if r.1 + 1 == c && r.2 == class => r.1 = c,
            _ => runs.push((c, c, class)),
        }
    }
    writeln!(out, "/// Non-zero canonical combining classes: (first, last, class).\npub static COMBINING_CLASS: [(u32, u32, u8); {}] = [", runs.len()).unwrap();
    for (a, b, class) in runs {
        writeln!(out, "    ({a:#x}, {b:#x}, {class}),").unwrap();
    }
    out.push_str("];\n");
    std::fs::write(target, out).unwrap();
}
