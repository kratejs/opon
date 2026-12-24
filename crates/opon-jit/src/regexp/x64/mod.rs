//! x86-64 code for a regular expression.
//!
//! Only registers that a caller has to save are used, so that there is nothing
//! to save (but see `open_frame`). Positions are negative: they count from the end of the input, which
//! makes the test for the end a comparison with a small constant. A backtrack
//! entry is one word, the position below and the code's offset above, and lies
//! on what else its site needs.
//!
//! Vector code may read past the input, but never past its last page.
//!
//! **ARM64** uses this compiler, too. `super::machine` is the assembler: on x86-64
//! `crate::asm`, on ARM64 `a64::like_x64`, which has the same operations,
//! registers and flags. For that to stay right:
//! - Conditions for unsigned numbers (`A`, `Ae`, `B`, `Be`) only follow a comparison
//!   or subtraction, or `bt`. The carry is another one after additions there, and
//!   none after `and`. Shifts and `neg32` set no flags.
//! - No bytes of instructions are written here. What `vex` cannot say is an
//!   operation of both assemblers, as is how code is entered and left.
//! - Vector registers 0 to 5 are free. Those from 8 on are for constants, which
//!   are the same in both halves.
//! - A new instruction of `vex` needs a line in `a64::like_x64`. It panics when it
//!   is first made, so `tests/regexp.rs` finds it, on ARM64 only.

use std::mem::offset_of;

mod ops;
mod search;

use super::classify::{Classifier, Constants, Lanes, words as eight};
use super::flow::{Flow, Push, Site, Top};
use super::machine::*;
use super::set::{High, Set, both, complement, except, is_empty};
use opon_regexp::UNSET;
use opon_regexp::native::{
    Assertion, Buckets, ByteSet, Context, Filter, INFINITE, LoopKind, Op, Prefilter, Probe,
    Program, REGISTERS, Start, back_reference, contains, refill,
};
use opon_syntax::names::FxHashMap;

/// The end of the input.
const END: u8 = RDI;
/// The position, from the end.
const AT: u8 = RSI;
const CTX: u8 = R8;
/// The top of the backtrack stack.
const SP: u8 = R9;
/// The position of the start of the input: minus its length.
const BEGIN: u8 = R10;
/// Where the attempt began. While looking for a start, anything.
const START: u8 = R11;
/// A second position. `rax` and `rdx` are free for everything.
const CUR: u8 = RCX;

/// Vector registers: 0 to 7 for tests, constants from here.
const CONSTANTS: u8 = 8;

const MAX_STRETCH: usize = 64;
const PAGE: i32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Label(u32);

/// What is known at some point.
#[derive(Clone, Debug)]
struct State {
    /// The position is this far behind `AT`.
    ahead: i32,
    /// So many units follow at least.
    checked: i32,
    /// The next unit, and the one before; `end` allows that there is none.
    next: Filter,
    before: Filter,
}

impl Default for State {
    fn default() -> Self {
        State {
            ahead: 0,
            checked: 0,
            next: Filter::ANY,
            before: Filter::ANY,
        }
    }
}

/// One unit of a stretch of fixed length.
#[derive(Clone, Copy)]
enum Element<'a> {
    /// `x | mask == value`
    Unit(u16, u16),
    Set(Set<'a>),
}

impl Element<'_> {
    /// Allows everything it matches.
    fn filter(&self) -> Filter {
        match self {
            Element::Unit(value, mask) => {
                let mut f = Filter {
                    high: *value > 0xFF,
                    ..Filter::default()
                };
                for c in [*value, value & !mask] {
                    if let Ok(b) = u8::try_from(c) {
                        f.bytes.insert(b);
                    }
                }
                f
            }
            Element::Set(set) => set.filter(),
        }
    }
}

/// What the scan for a start looks for.
#[derive(Clone, Copy)]
enum Hunt<'a> {
    Pair(Probe, Probe),
    Buckets(&'a Buckets),
}

impl<'a> Hunt<'a> {
    /// The most units of the buckets that are looked at.
    const MAX: usize = 3;

    fn len(&self) -> usize {
        match self {
            Hunt::Pair(..) => 2,
            Hunt::Buckets(b) => b.len.min(Self::MAX),
        }
    }
    /// How far behind its start a hit reaches.
    fn reach(&self) -> i32 {
        match self {
            Hunt::Pair(a, b) => a.offset.max(b.offset).into(),
            Hunt::Buckets(_) => self.len() as i32 - 1,
        }
    }
    /// Whether Latin-1 has no hits.
    fn is_wide(&self) -> bool {
        matches!(self, Hunt::Pair(a, b) if a.value > 0xFF || b.value > 0xFF)
    }
    fn constants(&self, wide: bool) -> Vec<[u8; 16]> {
        match self {
            Hunt::Pair(a, b) => [a.value, a.mask, b.value, b.mask]
                .into_iter()
                .map(|v| if wide { eight(v) } else { [v as u8; 16] })
                .collect(),
            Hunt::Buckets(b) => {
                let mut all = vec![[15; 16], eight(0xFF)];
                (0..self.len()).for_each(|i| all.extend([b.low[i], b.high[i]]));
                all
            }
        }
    }
    /// The same as sets by offset, for one unit at a time. These may let more
    /// through than the buckets do.
    fn sets(&self) -> Vec<(i32, Element<'a>)> {
        match self {
            Hunt::Pair(a, b) => [a, b]
                .map(|p| (p.offset.into(), Element::Unit(p.value, p.mask)))
                .into(),
            Hunt::Buckets(b) => (0..self.len())
                .map(|i| {
                    let mut bytes = ByteSet::default();
                    (0..=255u8)
                        .filter(|&u| {
                            b.low[i][usize::from(u & 15)] & b.high[i][usize::from(u >> 4)] != 0
                        })
                        .for_each(|u| bytes.insert(u));
                    let high = if bytes.contains(255) {
                        High::All
                    } else {
                        High::None
                    };
                    let set = Set {
                        bytes,
                        high,
                        class: None,
                    };
                    (i as i32, Element::Set(set))
                })
                .collect(),
        }
    }
}

type Later<'a> = Box<dyn FnOnce(&mut Compiler<'a>) + 'a>;

struct Compiler<'a> {
    a: Asm,
    program: &'a Program,
    flow: Flow,
    wide: bool,
    /// Bytes in a unit.
    scale: u8,
    labels: Vec<usize>,
    jumps: Vec<(usize, Label)>,
    /// Places for the offset of a label from the start of the code.
    offsets: Vec<(usize, Label)>,
    ops: Vec<Label>,
    /// What is known at ops that only one other leads to.
    known: FxHashMap<usize, State>,
    state: State,
    resume: FxHashMap<Site, Label>,
    wanted: Vec<Site>,
    constants: FxHashMap<[u8; 16], Label>,
    patches: Vec<(usize, [u8; 16])>,
    /// Sets of bytes that share tables, eight a table.
    tables: Vec<ByteSet>,
    table_labels: Vec<Label>,
    /// Code that is seldom needed.
    later: Vec<Later<'a>>,
    attempt_failed: Label,
    no_match: Label,
    stopped: Label,
    varies: Label,
    refill: Label,
    origin: Label,
    /// What was known where lookarounds begin.
    looks: FxHashMap<usize, State>,
    /// The most words that can be pushed between two looks at the limit.
    slack: usize,
}

/// Returns the code and its slack (see `opon_regexp::native::Code`).
pub fn compile(program: &Program, wide: bool) -> Option<(Vec<u8>, usize)> {
    let flow = Flow::new(program);
    let mut c = Compiler {
        a: Asm::default(),
        program,
        flow,
        wide,
        scale: if wide { 2 } else { 1 },
        labels: Vec::new(),
        jumps: Vec::new(),
        offsets: Vec::new(),
        ops: Vec::new(),
        known: FxHashMap::default(),
        state: State::default(),
        resume: FxHashMap::default(),
        wanted: Vec::new(),
        constants: FxHashMap::default(),
        patches: Vec::new(),
        tables: Vec::new(),
        table_labels: Vec::new(),
        later: Vec::new(),
        attempt_failed: Label(0),
        no_match: Label(0),
        stopped: Label(0),
        varies: Label(0),
        refill: Label(0),
        origin: Label(0),
        looks: FxHashMap::default(),
        slack: 8,
    };
    c.attempt_failed = c.label();
    c.no_match = c.label();
    c.stopped = c.label();
    c.varies = c.label();
    c.refill = c.label();
    c.origin = c.here();
    c.ops = (0..program.ops.len()).map(|_| c.label()).collect();
    c.search();
    let mut at = 0;
    while at < program.ops.len() {
        at = c.op(at)?;
    }
    // Sites can want others, and both can have parts for later.
    loop {
        if let Some(later) = c.later.pop() {
            later(&mut c);
        } else if let Some(site) = c.wanted.pop() {
            c.site(site);
        } else {
            break;
        }
    }
    c.ends();
    c.finish()
}

/// The units that are not in a set which has all or nothing above U+00FF, or
/// ranges there; the rest of these goes to the outside as well.
fn outside_of<'a>(set: &Set<'a>) -> Set<'a> {
    Set {
        bytes: ByteSet(set.bytes.0.map(|w| !w)),
        high: match set.high {
            High::None => High::All,
            _ => High::None,
        },
        class: None,
    }
}

/// The context's field at an offset.
fn field(offset: usize) -> Mem {
    Mem::at(CTX, offset as i32)
}

fn register(r: u32) -> Mem {
    field(REGISTERS + r as usize * 4)
}

const SPILL: usize = offset_of!(Context, saved) + 7 * 8;
const COUNTER: usize = offset_of!(Context, saved) + 6 * 8;

fn newlines() -> Set<'static> {
    let mut bytes = ByteSet::default();
    bytes.insert(0xA);
    bytes.insert(0xD);
    Set {
        bytes,
        high: High::Ranges(&[(0x2028, 0x2029)]),
        class: None,
    }
}

fn words(folding: bool) -> Set<'static> {
    let mut bytes = ByteSet::default();
    (0..=255u8)
        .filter(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .for_each(|b| bytes.insert(b));
    Set {
        bytes,
        high: if folding {
            High::Ranges(&[(0x17F, 0x17F), (0x212A, 0x212A)])
        } else {
            High::None
        },
        class: None,
    }
}

fn unknown_but_there() -> Filter {
    Filter {
        end: false,
        ..Filter::ANY
    }
}

impl<'a> Compiler<'a> {
    // ---- labels ------------------------------------------------------------

    fn label(&mut self) -> Label {
        self.labels.push(usize::MAX);
        Label(self.labels.len() as u32 - 1)
    }
    fn bind(&mut self, l: Label) {
        debug_assert!(self.labels[l.0 as usize] == usize::MAX);
        self.labels[l.0 as usize] = self.a.pos();
    }
    fn here(&mut self) -> Label {
        let l = self.label();
        self.bind(l);
        l
    }
    fn jmp(&mut self, l: Label) {
        let at = self.a.jmp();
        self.jumps.push((at, l));
    }
    fn jcc(&mut self, cc: C, l: Label) {
        let at = self.a.jcc(cc);
        self.jumps.push((at, l));
    }
    fn call(&mut self, l: Label) {
        let at = self.a.call();
        self.jumps.push((at, l));
    }
    fn lea_label(&mut self, dst: u8, l: Label) {
        let at = self.a.lea_code(dst);
        self.jumps.push((at, l));
    }
    fn later(&mut self, f: impl FnOnce(&mut Compiler<'a>) + 'a) {
        self.later.push(Box::new(f));
    }

    /// `None` if the code is too large for some jump.
    fn finish(mut self) -> Option<(Vec<u8>, usize)> {
        let align = |a: &mut Asm| {
            while !a.pos().is_multiple_of(16) {
                a.byte(0xCC);
            }
        };
        align(&mut self.a);
        for (at, value) in std::mem::take(&mut self.patches) {
            let l = match self.constants.get(&value) {
                Some(&l) => l,
                None => {
                    let l = self.here();
                    self.constants.insert(value, l);
                    value.iter().for_each(|&b| self.a.byte(b));
                    l
                }
            };
            self.jumps.push((at, l));
        }
        for (i, l) in std::mem::take(&mut self.table_labels)
            .into_iter()
            .enumerate()
        {
            self.bind(l);
            let sets = &self.tables[i * 8..self.tables.len().min(i * 8 + 8)];
            let mut table = [0; 256];
            for (k, set) in sets.iter().enumerate() {
                set.iter().for_each(|b| table[usize::from(b)] |= 1 << k);
            }
            self.a.code.extend_from_slice(&table);
        }
        for &(at, l) in &self.jumps {
            let target = self.labels[l.0 as usize];
            debug_assert!(target != usize::MAX, "a label is nowhere");
            self.a.patch(at, target);
        }
        for &(at, l) in &self.offsets {
            let target = self.labels[l.0 as usize] as u32;
            self.a.patch_offset(at, target);
        }
        let code = std::mem::take(&mut self.a.code);
        self.a.is_good().then_some((code, self.slack))
    }

    // ---- positions -----------------------------------------------------------

    /// The unit `disp` behind the position in `reg`.
    fn unit(&self, reg: u8, disp: i32) -> Mem {
        let scale = self.scale;
        Mem::idx(END, reg, scale, disp * i32::from(scale))
    }
    fn load_unit(&mut self, dst: u8, m: Mem) {
        if self.wide {
            self.a.load_small(0xB7, dst, m);
        } else {
            self.a.load8(dst, m);
        }
    }
    /// Makes `AT` the position.
    fn settle(&mut self) {
        let ahead = std::mem::take(&mut self.state.ahead);
        if ahead != 0 {
            self.a.alu_imm(Alu::Add, true, AT, ahead);
        }
    }
    /// Goes to `no` unless `count` units follow the position.
    fn need(&mut self, count: i32, no: Label) {
        if self.state.checked < count {
            let far = self.state.ahead + count;
            if far == 1 {
                self.a.test(true, AT, AT);
                self.jcc(C::Ge, no);
            } else {
                self.a.alu_imm(Alu::Cmp, true, AT, -far);
                self.jcc(C::G, no);
            }
            self.state.checked = count;
            self.state.next.end = false;
        }
    }

    // ---- testing one unit -------------------------------------------------------

    fn table(&mut self, set: &ByteSet) -> (Label, u8) {
        let i = match self.tables.iter().position(|t| t == set) {
            Some(i) => i,
            None => {
                self.tables.push(*set);
                self.tables.len() - 1
            }
        };
        if i / 8 == self.table_labels.len() {
            let l = self.label();
            self.table_labels.push(l);
        }
        (self.table_labels[i / 8], 1 << (i % 8))
    }

    /// Goes to `no` if `eax` is outside of the range.
    fn in_range(&mut self, (a, b): (u16, u16), no: Label) {
        let max = if self.wide { 0xFFFF } else { 0xFF };
        let (a, b) = (i32::from(a), i32::from(b));
        if a == b {
            self.a.alu_imm(Alu::Cmp, false, RAX, a);
            self.jcc(C::Ne, no);
        } else if a == 0 && b == max {
        } else if a == 0 {
            self.a.alu_imm(Alu::Cmp, false, RAX, b);
            self.jcc(C::A, no);
        } else if b == max {
            self.a.alu_imm(Alu::Cmp, false, RAX, a);
            self.jcc(C::B, no);
        } else {
            self.a.lea32(RDX, Mem::at(RAX, -a));
            self.a.alu_imm(Alu::Cmp, false, RDX, b - a);
            self.jcc(C::A, no);
        }
    }
    /// Goes to `no` if `eax` is in the range.
    fn out_of_range(&mut self, (a, b): (u16, u16), no: Label) {
        let max = if self.wide { 0xFFFF } else { 0xFF };
        let (a, b) = (i32::from(a), i32::from(b));
        if a == b {
            self.a.alu_imm(Alu::Cmp, false, RAX, a);
            self.jcc(C::E, no);
        } else if a == 0 && b == max {
            self.jmp(no);
        } else if a == 0 {
            self.a.alu_imm(Alu::Cmp, false, RAX, b);
            self.jcc(C::Be, no);
        } else if b == max {
            self.a.alu_imm(Alu::Cmp, false, RAX, a);
            self.jcc(C::Ae, no);
        } else {
            self.a.lea32(RDX, Mem::at(RAX, -a));
            self.a.alu_imm(Alu::Cmp, false, RDX, b - a);
            self.jcc(C::Be, no);
        }
    }
    fn in_ranges(&mut self, ranges: &[(u16, u16)], no: Label) {
        let Some((&last, others)) = ranges.split_last() else {
            self.jmp(no);
            return;
        };
        if others.is_empty() {
            self.in_range(last, no);
            return;
        }
        let yes = self.label();
        for &r in others {
            self.out_of_range(r, yes);
        }
        self.in_range(last, no);
        self.bind(yes);
    }

    /// Goes to `no` unless the unit in `eax` is in the set. Uses `rdx`.
    fn is_in(&mut self, set: &Set<'a>, no: Label) {
        const FEW: usize = 2;
        let max = if self.wide { 0xFFFF } else { 0xFF };
        let ranges = set.ranges(self.wide);
        if let Some(ranges) = &ranges {
            let gaps = complement(ranges, max);
            if ranges.len() <= FEW && ranges.len() <= gaps.len() {
                self.in_ranges(ranges, no);
                return;
            }
            if gaps.len() <= FEW {
                gaps.iter().for_each(|&g| self.out_of_range(g, no));
                return;
            }
        }
        let (table, bit) = self.table(&set.bytes);
        let yes = self.label();
        if self.wide {
            self.a.alu_imm(Alu::Cmp, false, RAX, 0xFF);
            match set.high {
                High::None => self.jcc(C::A, no),
                High::All => self.jcc(C::A, yes),
                _ => {
                    let high = self.label();
                    self.jcc(C::A, high);
                    let set = *set;
                    self.later(move |c| {
                        c.bind(high);
                        c.is_high_in(&set, no);
                        c.jmp(yes);
                    });
                }
            }
        }
        self.lea_label(RDX, table);
        self.a.test_mem8_imm(Mem::idx(RDX, RAX, 1, 0), bit);
        self.jcc(C::E, no);
        self.bind(yes);
    }

    /// The same for a unit above U+00FF in a set that has ranges or pages.
    fn is_high_in(&mut self, set: &Set<'a>, no: Label) {
        match set.high {
            High::Ranges(r) => {
                let ranges: Vec<(u16, u16)> = r
                    .iter()
                    .filter(|r| r.0 <= 0xFFFF)
                    .map(|r| (r.0 as u16, r.1.min(0xFFFF) as u16))
                    .collect();
                self.in_ranges(&ranges, no);
            }
            High::Pages { index, pages } => {
                self.a.store(field(SPILL), RCX);
                self.a.mov32(RCX, RAX);
                self.a.shift32(5, RCX, 8);
                self.a.imm(RDX, index.as_ptr() as u64);
                self.a.load8(RCX, Mem::idx(RDX, RCX, 1, 0));
                self.a.shift32(4, RCX, 8);
                self.a.alu_imm(Alu::And, false, RAX, 0xFF);
                self.a.alu(Alu::Or, false, RAX, RCX);
                self.a.mov32(RCX, RAX);
                self.a.shift32(5, RCX, 6);
                self.a.imm(RDX, pages.as_ptr() as u64);
                self.a.load(RDX, Mem::idx(RDX, RCX, 8, 0));
                self.a.load(RCX, field(SPILL));
                self.a.bt(RDX, RAX);
                self.jcc(C::Ae, no);
            }
            High::All => {}
            High::None => self.jmp(no),
        }
    }

    /// Goes to `no` unless the unit at `m`, which has to exist, is in the set.
    fn test(&mut self, set: &Set<'a>, m: Mem, no: Label) {
        if let Some([(a, b)]) = set.ranges(self.wide).as_deref()
            && a == b
            && !self.wide
        {
            self.a.cmp_mem8_imm(m, *a as u8);
            self.jcc(C::Ne, no);
            return;
        }
        self.load_unit(RAX, m);
        self.is_in(set, no);
    }

    /// Goes to `no` unless the filter allows what follows position `reg + disp`
    /// (precedes `reg` if `back`), of which `known` holds.
    fn allows(&mut self, f: &Filter, reg: u8, disp: i32, back: bool, known: &Filter, no: Label) {
        let f = both(f, known);
        if is_empty(&f) {
            self.jmp(no);
            return;
        }
        let yes = self.label();
        let set = Set::of_filter(&f);
        let rest = set.covers(&Filter {
            end: false,
            ..*known
        });
        if known.end && (!f.end || !rest) {
            if back {
                self.a.alu(Alu::Cmp, true, reg, BEGIN);
                self.jcc(C::E, if f.end { yes } else { no });
            } else {
                if disp == 0 {
                    self.a.test(true, reg, reg);
                } else {
                    self.a.alu_imm(Alu::Cmp, true, reg, -disp);
                }
                self.jcc(C::Ge, if f.end { yes } else { no });
            }
        }
        if !rest {
            let m = self.unit(reg, if back { -1 } else { disp });
            self.test(&set, m, no);
        }
        self.bind(yes);
    }

    // ---- runs ------------------------------------------------------------------

    /// Fills vector registers from `CONSTANTS` with constants, both halves.
    fn load_constants(&mut self, k: &Classifier, first: u8) {
        for (i, &constant) in k.constants.iter().enumerate() {
            let at = self
                .a
                .vex(2, 1, false, true, 0x5A, first + i as u8, 0, Operand::Code);
            self.patches.push((at, constant));
        }
    }
    fn zero_upper(&mut self) {
        self.a.zero_upper();
    }
    /// Goes to `far` if a vector of `bytes` at `rax` may be on two pages.
    fn same_page(&mut self, bytes: i32, far: Label) {
        self.a.mov32(RDX, RAX);
        self.a.alu_imm(Alu::And, false, RDX, PAGE - 1);
        self.a.alu_imm(Alu::Cmp, false, RDX, PAGE - bytes);
        self.jcc(C::A, far);
    }
    fn classify(&mut self, k: &Classifier, m: Mem, long: bool) {
        let from = if long {
            Constants::Registers(CONSTANTS)
        } else {
            Constants::Code
        };
        k.emit(&mut self.a, m, long, 0, from, &mut self.patches);
    }
    /// Adds the index of the lowest bit in `edx` to `CUR`, in units.
    fn add_lowest(&mut self, k: &Classifier) {
        self.a.tzcnt32(RDX, RDX);
        if k.lanes == Lanes::Words {
            self.a.shift32(5, RDX, 1);
        }
        self.a.alu(Alu::Add, true, CUR, RDX);
    }

    /// Moves `CUR` over units in the set, to the end at most. Only `most` of them
    /// matter; it may stop behind these.
    fn run(&mut self, set: &Set<'a>, not_at_end: bool, most: u32) {
        let max = if self.wide { 0xFFFF } else { 0xFF };
        if let Some(ranges) = set.ranges(self.wide) {
            if ranges.is_empty() {
                return;
            }
            if ranges[..] == [(0, max)] {
                self.a.imm(CUR, 0);
                return;
            }
        }
        let k = Classifier::new(set, self.wide);
        let (units, bytes) = (k.units(), k.bytes());
        let short = most <= units as u32;
        let shifted = i32::from(k.lanes == Lanes::Words);
        let [load, found, near, more, zero, done] = std::array::from_fn(|_| self.label());
        let start = self.here();
        if !not_at_end || !k.exact {
            self.a.test(true, CUR, CUR);
            self.jcc(C::E, done);
        }
        let m = self.unit(CUR, 0);
        self.a.lea(RAX, m);
        self.same_page(bytes, near);
        self.bind(load);
        self.classify(&k, Mem::at(RAX, 0), false);
        self.a.imm(RAX, 0);
        self.a.test(false, RDX, RDX);
        self.jcc(C::E, more);
        self.add_lowest(&k);
        self.a.cmov(C::G, CUR, RAX);
        self.bind(found);
        if !k.exact {
            // It stopped at the first unit from 255 up. Go on one by one.
            let one = self.label();
            self.a.test(true, CUR, CUR);
            self.jcc(C::E, done);
            self.load_unit(RAX, m);
            self.a.alu_imm(Alu::Cmp, false, RAX, 0xFF);
            self.jcc(C::Ae, one);
            let set = *set;
            self.later(move |c| {
                c.bind(one);
                let again = c.here();
                c.is_in(&set, done);
                c.a.alu_imm(Alu::Add, true, CUR, 1);
                c.jcc(C::E, done);
                c.load_unit(RAX, m);
                c.a.alu_imm(Alu::Cmp, false, RAX, 0xFF);
                c.jcc(C::Ae, again);
                c.jmp(start);
            });
        }
        self.bind(done);
        self.later(move |c| {
            // The vector may reach into the next page.
            c.bind(near);
            c.a.alu_imm(Alu::Cmp, true, CUR, -units);
            c.jcc(C::Le, load);
            // Take the last one of the input instead. If that begins before the
            // input, then on the same page.
            let last = c.here();
            c.classify(&k, Mem::at(END, -bytes), false);
            c.a.lea32(RAX, Mem::idx(CUR, CUR, 1, units * 2));
            if shifted == 0 {
                c.a.lea32(RAX, Mem::at(CUR, units));
            }
            // shrx edx, edx, eax
            c.a.vex(2, 3, false, false, 0xF7, RDX, RAX, Operand::Reg(RDX));
            c.a.test(false, RDX, RDX);
            c.jcc(C::E, zero);
            c.add_lowest(&k);
            c.jmp(found);

            c.bind(more);
            c.a.alu_imm(Alu::Add, true, CUR, units);
            if short {
                c.jcc(C::L, found);
            } else {
                c.jcc(C::Ge, zero);
                let (tail, hit) = (c.label(), c.label());
                c.a.alu_imm(Alu::Cmp, true, CUR, -2 * units);
                c.jcc(C::G, tail);
                c.a.store(field(COUNTER), CUR);
                c.load_constants(&k, CONSTANTS);
                let again = c.here();
                c.classify(&k, m, true);
                c.a.test(false, RDX, RDX);
                c.jcc(C::Ne, hit);
                c.a.alu_imm(Alu::Add, true, CUR, 2 * units);
                c.a.alu_imm(Alu::Cmp, true, CUR, -2 * units);
                c.jcc(C::Le, again);
                c.pay();
                c.zero_upper();
                c.bind(tail);
                c.a.alu_imm(Alu::Cmp, true, CUR, -units);
                c.jcc(C::G, last);
                c.classify(&k, m, false);
                c.a.test(false, RDX, RDX);
                let here = c.label();
                c.jcc(C::E, here);
                c.add_lowest(&k);
                c.jmp(found);
                c.bind(here);
                c.a.alu_imm(Alu::Add, true, CUR, units);
                c.jmp(tail);
                c.bind(hit);
                c.zero_upper();
                c.pay_kept();
                c.add_lowest(&k);
                c.jmp(found);
            }
            c.bind(zero);
            c.a.imm(CUR, 0);
            c.jmp(done);
        });
    }
    /// Takes fuel for the way from the position in `COUNTER` to `CUR`.
    fn pay(&mut self) {
        self.a.mov(RAX, CUR);
        self.a.alu_mem(Alu::Sub, true, RAX, field(COUNTER));
        self.a.shr(RAX, 8);
        // sub dword [fuel], eax
        self.a.load32(RDX, field(offset_of!(Context, fuel)));
        self.a.alu(Alu::Sub, false, RDX, RAX);
        self.a.store32(field(offset_of!(Context, fuel)), RDX);
    }
    /// The same, and `edx` stays.
    fn pay_kept(&mut self) {
        self.a.store(field(SPILL), RDX);
        self.pay();
        self.a.load(RDX, field(SPILL));
    }

    // ---- the backtrack stack ----------------------------------------------------

    /// Writes an entry `offset` bytes above the top, without moving it.
    fn push_entry(&mut self, to: Label, position: u8, offset: i32) {
        self.a.store32(Mem::at(SP, offset), position);
        let at = self.a.store32_offset(Mem::at(SP, offset + 4));
        self.offsets.push((at, to));
    }
    fn resume_label(&mut self, site: Site) -> Label {
        if let Some(&l) = self.resume.get(&site) {
            return l;
        }
        let l = self.label();
        self.resume.insert(site, l);
        self.wanted.push(site);
        l
    }
    /// Where failure goes with this on top of the stack.
    fn fail_to(&mut self, top: Top) -> Label {
        match top {
            Top::Empty => self.attempt_failed,
            Top::Is(site) => self.resume_label(site),
            Top::Varies => self.varies,
            Top::Unseen => self.no_match,
        }
    }
    fn fail(&mut self, at: usize) -> Label {
        self.fail_to(self.flow.top[at])
    }
    /// Pushes the alternative of op `at`, at the position in `AT`.
    fn push_choice(&mut self, at: usize) {
        let l = self.resume_label(Site::Choice(at as u32));
        self.push_entry(l, AT, 0);
        self.a.alu_imm(Alu::Add, true, SP, 8);
        self.slack += 1;
    }
    /// Pushes the registers that op `at` overwrites, if that matters.
    fn push_undo(&mut self, at: usize) {
        let registers = std::mem::take(&mut self.flow.undo[at]);
        if let Some(last) = registers.len().checked_sub(1) {
            for (i, &r) in registers.iter().enumerate() {
                self.a.load32(RAX, register(r));
                if i == last {
                    let l = self.resume_label(Site::Undo(at as u32));
                    self.push_entry(l, RAX, 8 * i as i32);
                } else {
                    self.a.store32(Mem::at(SP, 8 * i as i32), RAX);
                }
            }
            self.a
                .alu_imm(Alu::Add, true, SP, 8 * registers.len() as i32);
            self.slack += registers.len();
        }
        self.flow.undo[at] = registers;
    }

    /// Where control goes round: uses up fuel, and looks whether the stack is
    /// nearly full. Changes `rax` and `rdx`.
    fn poll(&mut self) {
        let (slow, on) = (self.label(), self.label());
        self.a.dec_mem32(field(offset_of!(Context, fuel)));
        self.jcc(C::L, slow);
        self.a.cmp_mem(SP, field(offset_of!(Context, stack_limit)));
        self.jcc(C::Ae, slow);
        self.bind(on);
        self.later(move |c| {
            c.bind(slow);
            c.call(c.refill);
            c.jmp(on);
        });
    }

    const SAVED: [u8; 6] = [END, AT, SP, BEGIN, START, CUR];

    /// Calls a function with the arguments that `arguments` puts in place, which
    /// may use them all. Only `rax` and `rdx` change. `odd` if the native stack
    /// is off by one word more than at the start.
    fn call_rust(&mut self, address: usize, odd: bool, arguments: impl FnOnce(&mut Asm)) {
        let place = |i: usize| field(offset_of!(Context, saved) + i * 8);
        for (i, r) in Self::SAVED.into_iter().enumerate() {
            self.a.store(place(i), r);
        }
        self.a.push(CTX);
        if odd {
            self.a.push(CTX);
        }
        arguments(&mut self.a);
        self.a.imm(RAX, address as u64);
        self.a.call_reg(RAX);
        if odd {
            self.a.pop(CTX);
        }
        self.a.pop(CTX);
        for (i, r) in Self::SAVED.into_iter().enumerate() {
            self.a.load(r, place(i));
        }
    }

    /// What a system needs to know of this code's frame, and to have done at its
    /// start and end: see the two in the assembler.
    fn open_frame(&mut self) {
        self.a.enter();
    }
    fn return_out(&mut self) {
        self.a.exit();
    }

    /// What all jump to.
    fn ends(&mut self) {
        self.bind(self.no_match);
        self.a.imm(RAX, 0);
        self.return_out();
        self.bind(self.stopped);
        self.a.imm(RAX, opon_regexp::native::STOPPED.into());
        self.return_out();
        self.bind(self.varies);
        self.a.load32(RAX, Mem::at(SP, -4));
        self.lea_label(RDX, self.origin);
        self.a.alu(Alu::Add, true, RAX, RDX);
        self.a.jmp_reg(RAX);
        self.bind(self.refill);
        self.a.begin_routine();
        self.call_rust(refill as *const () as usize, true, |a| {
            a.mov(RDI, CTX);
            a.mov(RSI, SP);
        });
        self.a.mov(SP, RAX);
        self.a.test(true, RAX, RAX);
        let gone = self.label();
        self.jcc(C::E, gone);
        self.a.end_routine();
        // Not back to where this was called, but out.
        self.bind(gone);
        self.a.leave_routine();
        self.jmp(self.stopped);
    }
}
