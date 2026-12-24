//! What can be known about a match before running the program: how it starts,
//! and a unit it must contain.

use crate::ast::{Assertion, Node};
use crate::charset::CharSet;
use crate::class::ByteSet;
use crate::emit::literal;
use crate::program::{Prefilter, Start};
use crate::simd::{Buckets, MAX_BUCKET_LEN, Probe};

const MAX_SEQUENCES: usize = 8;
const MAX_LEN: usize = 12;
const MAX_REQUIRED_FREQUENCY: u32 = 12;

/// What one unit of a match can be.
#[derive(Clone, Debug)]
struct Element {
    bytes: ByteSet,
    /// Units above U+00FF are possible.
    high: bool,
    literal: Option<(u16, u16)>,
}

/// The first units of some matches.
#[derive(Clone, Debug, Default)]
struct Sequence {
    elements: Vec<Element>,
    /// The sequence is everything the node matches, so more may be appended.
    exact: bool,
}

fn empty(exact: bool) -> Vec<Sequence> {
    vec![Sequence {
        elements: Vec::new(),
        exact,
    }]
}

fn literal_element((value, mask): (u16, u16)) -> Element {
    let mut bytes = ByteSet::default();
    for c in [value, value & !mask] {
        if let Ok(b) = u8::try_from(c) {
            bytes.insert(b);
        }
    }
    Element {
        bytes,
        high: value > 0xFF,
        literal: Some((value, mask)),
    }
}

fn sequences(node: &Node, unicode: bool) -> Vec<Sequence> {
    let mut units = Vec::new();
    if literal(node, unicode, &mut units) {
        let elements = units.into_iter().map(literal_element).collect();
        return vec![Sequence {
            elements,
            exact: true,
        }];
    }
    match node {
        Node::Empty | Node::Assert(_) | Node::Look { .. } => empty(true),
        Node::BackReference { .. } => empty(false),
        Node::Char { c, .. } => class_sequence(&CharSet::single(*c), unicode),
        Node::Set(set) => class_sequence(set, unicode),
        Node::Capture { body, .. } => sequences(body, unicode),
        Node::Cat(nodes) => {
            let mut all = empty(true);
            for n in nodes {
                if !append(&mut all, || sequences(n, unicode)) {
                    break;
                }
            }
            all
        }
        Node::Alt(nodes) => {
            let mut all = Vec::new();
            for n in nodes {
                all.extend(sequences(n, unicode));
                if all.len() > 4 * MAX_SEQUENCES {
                    merge(&mut all);
                }
                if all.iter().any(|s| s.elements.is_empty() && !s.exact) {
                    return empty(false);
                }
            }
            merge(&mut all);
            all
        }
        Node::Repeat { max: 0, .. } => empty(true),
        Node::Repeat { min, max, body, .. } => {
            let once = sequences(body, unicode);
            if *min == 0 {
                let mut all = once;
                all.iter_mut().for_each(|s| s.exact &= *max == 1);
                all.extend(empty(true));
                merge(&mut all);
                return all;
            }
            let mut all = once.clone();
            for _ in 1..(*min).min(MAX_LEN as u32) {
                if !append(&mut all, || once.clone()) {
                    break;
                }
            }
            if min != max || *min > MAX_LEN as u32 {
                all.iter_mut().for_each(|s| s.exact = false);
            }
            all
        }
    }
}

fn class_sequence(set: &CharSet, unicode: bool) -> Vec<Sequence> {
    let element = Element {
        bytes: ByteSet::from_set(set),
        high: set.intersects(0x100, u32::MAX),
        literal: None,
    };
    // A supplementary character is a second unit of which nothing is known.
    let exact = !unicode || !set.intersects(0x10000, u32::MAX);
    vec![Sequence {
        elements: vec![element],
        exact,
    }]
}

/// Extends each exact sequence by each of `next`. False if none can grow.
fn append(all: &mut Vec<Sequence>, next: impl FnOnce() -> Vec<Sequence>) -> bool {
    let grows = |s: &Sequence| s.exact && s.elements.len() < MAX_LEN;
    let count = all.iter().filter(|s| grows(s)).count();
    if count == 0 {
        return false;
    }
    let next = next();
    if all.len() - count + count * next.len() > MAX_SEQUENCES {
        all.iter_mut().for_each(|s| s.exact = false);
        return false;
    }
    let mut out = Vec::new();
    for s in all.drain(..) {
        if !grows(&s) {
            out.push(Sequence { exact: false, ..s });
            continue;
        }
        for n in &next {
            let mut s = s.clone();
            let room = MAX_LEN - s.elements.len();
            s.exact = n.exact && n.elements.len() <= room;
            s.elements.extend(n.elements.iter().take(room).cloned());
            out.push(s);
        }
    }
    *all = out;
    true
}

/// Reduces the number of sequences to what the buckets can hold.
fn merge(all: &mut Vec<Sequence>) {
    if all.len() <= MAX_SEQUENCES {
        return;
    }
    // Neighbours after sorting share a first unit more often.
    all.sort_by_key(|s| s.elements.first().map(|e| e.bytes.0));
    let per_bucket = all.len().div_ceil(MAX_SEQUENCES);
    let merged = all.chunks(per_bucket).map(|chunk| {
        let len = chunk.iter().map(|s| s.elements.len()).min().unwrap_or(0);
        let mut elements = chunk[0].elements[..len].to_vec();
        for s in &chunk[1..] {
            for (e, o) in elements.iter_mut().zip(&s.elements) {
                e.bytes.union(&o.bytes);
                e.high |= o.high;
                if e.literal != o.literal {
                    e.literal = None;
                }
            }
        }
        let exact = chunk.iter().all(|s| s.exact && s.elements.len() == len);
        Sequence { elements, exact }
    });
    *all = merged.collect();
}

/// A guess at how common a byte is, in parts per 1024.
fn frequency(b: u8) -> u32 {
    match b {
        b' ' => 150,
        b'e' | b't' | b'a' => 70,
        b'o' | b'i' | b'n' | b's' | b'r' => 50,
        b'h' | b'l' | b'd' | b'c' | b'u' | b'm' => 30,
        b'f' | b'p' | b'g' | b'w' | b'y' | b'b' | b'v' => 15,
        b'\n' | b',' | b'.' | b'-' | b'"' | b'/' | b'0'..=b'9' => 12,
        b'k' | b'x' | b'j' | b'q' | b'z' => 4,
        b'A'..=b'Z' | b'(' | b')' | b'=' | b'_' | b':' | b'\'' | b';' | b'<' | b'>' => 6,
        _ => 1,
    }
}

fn probe(element: &Element, offset: usize) -> Option<(u32, Probe)> {
    let (value, mask) = element.literal?;
    let cost = if value > 0xFF {
        1
    } else {
        element.bytes.iter().map(frequency).sum()
    };
    Some((
        cost,
        Probe {
            offset: offset as u8,
            value,
            mask,
        },
    ))
}

/// If the pattern starts with a positive lookbehind for strings of one
/// length, those strings followed by the rest, and that length.
fn behind_sequences(root: &Node, unicode: bool) -> Option<(Vec<Sequence>, usize)> {
    let (first, rest) = match root {
        Node::Cat(nodes) => nodes.split_first()?,
        node => (node, &[][..]),
    };
    let Node::Look {
        behind: true,
        negated: false,
        body,
        ..
    } = first
    else {
        return None;
    };
    let mut all = sequences(body, unicode);
    let shift = all.first()?.elements.len();
    if shift == 0 || all.iter().any(|s| !s.exact || s.elements.len() != shift) {
        return None;
    }
    for n in rest {
        if !append(&mut all, || sequences(n, unicode)) {
            break;
        }
    }
    Some((all, shift))
}

/// Picks the scan for candidate starts, and how far before a start it hits.
pub fn prefilter(root: &Node, unicode: bool) -> (Prefilter, usize) {
    if let Some((all, shift)) = behind_sequences(root, unicode) {
        return (scan_for(&all), shift);
    }
    (scan_for(&sequences(root, unicode)), 0)
}

fn scan_for(all: &[Sequence]) -> Prefilter {
    let len = all.iter().map(|s| s.elements.len()).min().unwrap_or(0);
    if len == 0 {
        return Prefilter::None;
    }
    if let [s] = all {
        let mut probes: Vec<_> = s
            .elements
            .iter()
            .enumerate()
            .filter_map(|(i, e)| probe(e, i))
            .collect();
        probes.sort_by_key(|p| p.0);
        match probes[..] {
            [(_, a), (_, b), ..] => return Prefilter::Pair(a, b),
            [(_, a)] if len == 1 => return Prefilter::Pair(a, a),
            _ => {}
        }
    }
    let len = len.min(MAX_BUCKET_LEN);
    let mut buckets = Buckets {
        len,
        low: [[0; 16]; MAX_BUCKET_LEN],
        high: [[0; 16]; MAX_BUCKET_LEN],
    };
    let mut add = |at: usize, bucket: u8, b: u8| {
        buckets.low[at][usize::from(b & 15)] |= bucket;
        buckets.high[at][usize::from(b >> 4)] |= bucket;
    };
    let mut density = 1024;
    for i in 0..len {
        let mut here = 0;
        // A bucket is a product of nibble sets, which is too coarse for most
        // classes. With one sequence, spread its rows over all buckets.
        let mut rows: Vec<(u16, u8)> = Vec::new();
        for (k, s) in all.iter().enumerate() {
            let e = &s.elements[i];
            let bytes = e.bytes.iter().chain(e.high.then_some(255));
            if all.len() > 1 {
                bytes.for_each(|b| add(i, 1 << k, b));
            } else {
                let mut columns = [0u16; 16];
                bytes.for_each(|b| columns[usize::from(b >> 4)] |= 1 << (b & 15));
                for (row, &set) in columns.iter().enumerate().filter(|c| *c.1 != 0) {
                    let known = rows.iter().find(|r| r.0 == set).map(|r| r.1);
                    let bucket = known.unwrap_or(rows.len().min(7) as u8);
                    rows.push((set, bucket));
                    for low in (0..16).filter(|l| set >> l & 1 != 0) {
                        // Later positions must accept whatever bucket the
                        // first one chose, so only one position is split.
                        add(
                            i,
                            if i == 0 { 1 << bucket } else { 0xFF },
                            (row as u8) << 4 | low,
                        );
                    }
                }
            }
            here += e.bytes.iter().map(frequency).sum::<u32>() + if e.high { 100 } else { 0 };
        }
        density = density * here.min(1024) / 1024;
    }
    // Scanning only pays if it skips something.
    if density > 600 {
        Prefilter::None
    } else {
        Prefilter::Buckets(Box::new(buckets))
    }
}

/// Finds a unit that every match contains, if it is rare enough to be worth
/// looking for before each attempt.
pub fn required(node: &Node, unicode: bool) -> Option<Probe> {
    fn walk(node: &Node, unicode: bool, best: &mut Option<(u32, Probe)>) {
        let mut units = Vec::new();
        if literal(node, unicode, &mut units) {
            for u in units {
                if let Some(p) = probe(&literal_element(u), 0)
                    && best.is_none_or(|b| p.0 < b.0)
                {
                    *best = Some(p);
                }
            }
            return;
        }
        match node {
            Node::Cat(nodes) => nodes.iter().for_each(|n| walk(n, unicode, best)),
            Node::Capture { body, .. } => walk(body, unicode, best),
            Node::Repeat { min, body, .. } if *min > 0 => walk(body, unicode, best),
            _ => {}
        }
    }
    let mut best = None;
    walk(node, unicode, &mut best);
    best.filter(|b| b.0 <= MAX_REQUIRED_FREQUENCY).map(|b| b.1)
}

/// Where matches can start, judging by leading assertions.
pub fn start(node: &Node) -> Start {
    match node {
        Node::Assert(Assertion::InputStart) => Start::Input,
        Node::Assert(Assertion::LineStart) => Start::Line,
        Node::Capture { body, .. } => start(body),
        Node::Repeat { min, body, .. } if *min > 0 => start(body),
        Node::Cat(nodes) => {
            for n in nodes {
                let s = start(n);
                if s != Start::Anywhere {
                    return s;
                }
                if !matches!(n, Node::Assert(_) | Node::Look { .. }) {
                    break;
                }
            }
            Start::Anywhere
        }
        Node::Alt(nodes) => {
            let starts: Vec<Start> = nodes.iter().map(start).collect();
            if starts.contains(&Start::Anywhere) {
                Start::Anywhere
            } else if starts.contains(&Start::Line) {
                Start::Line
            } else {
                Start::Input
            }
        }
        _ => Start::Anywhere,
    }
}
