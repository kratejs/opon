//! Where a match can start.

use super::*;

/// See `Compiler::anchored_loop`.
#[derive(Clone, Copy)]
struct AnchoredLoop {
    /// The alternative it is in.
    begin: usize,
    op: usize,
    class: u16,
    min: u32,
    /// What follows, with its mask; otherwise the end of the input.
    unit: Option<(u16, u16)>,
}

impl<'a> Compiler<'a> {
    // ---- the search ---------------------------------------------------------------

    pub(super) fn search(&mut self) {
        let program = self.program;
        self.open_frame();
        // From `extern "sysv64" fn(end, len, from, context)`.
        self.a.mov(CTX, RCX);
        self.a.imm(BEGIN, 0);
        self.a.alu(Alu::Sub, true, BEGIN, RSI);
        self.a.lea(AT, Mem::idx(BEGIN, RDX, 1, 0));
        self.a.load(SP, field(offset_of!(Context, stack)));
        self.push_entry(self.attempt_failed, AT, 0);
        self.a.alu_imm(Alu::Add, true, SP, 8);
        let (once, scan) = (self.label(), self.label());
        self.a.cmp_mem32_imm(field(offset_of!(Context, once)), 0);
        self.jcc(C::Ne, once);
        self.bind(scan);
        let anchored = self.anchored_loop();
        let fused = match anchored {
            None => self.fused_loop(),
            Some(_) => None,
        };
        let first = if let Some(a) = anchored {
            self.find_behind(a, scan);
            program.first
        } else if let Some((op, class)) = fused {
            self.find_loop(op, class);
            program.first
        } else {
            self.find_start(scan)
        };
        let mut state = State {
            next: first,
            checked: i32::from(!first.end),
            ..State::default()
        };
        if program.start == Start::Word {
            state.before = Set::outside(&words(false).filter()).filter();
            state.before.end = true;
        }
        let entry = program.entry;
        let begin = self.ops[entry];
        let attempt = self.here();
        self.a.mov(START, AT);
        self.reset_groups();
        // Otherwise the code of op 0 is next.
        if entry != 0 {
            self.jmp(begin);
        }
        if self.flow.from[entry] == u32::from(entry != 0) {
            self.known.insert(entry, state);
        }
        // Only one position, which the scan has not looked at.
        self.later(move |c| {
            c.bind(once);
            let no = c.no_match;
            if entry != 0
                && let Op::Assert(a) = program.ops[0]
            {
                c.state = State::default();
                c.assert(a, &Filter::ANY, false, no);
            }
            c.allows(&first, AT, 0, false, &Filter::ANY, no);
            c.jmp(attempt);
        });
        self.later(move |c| {
            c.bind(c.attempt_failed);
            c.a.cmp_mem32_imm(field(offset_of!(Context, once)), 0);
            let no = c.no_match;
            c.jcc(C::Ne, no);
            c.a.mov(AT, START);
            c.poll();
            if fused.is_some() || anchored.is_some() {
                c.a.load(AT, field(offset_of!(Context, loop_end)));
            } else if let Some((class, wide)) = program.leading_loop {
                let set = Set::of_class(&program.classes[usize::from(class)]);
                // Halves of pairs may be in the class where the pair is not.
                let class = &program.classes[usize::from(class)];
                let halves = || (0xD800..0xE000).any(|c| class.contains(c));
                if !(c.wide && wide) || class.has_all_high() || !halves() {
                    c.a.mov(CUR, AT);
                    c.run(&set, false, INFINITE);
                    c.a.mov(AT, CUR);
                }
            }
            c.a.alu_imm(Alu::Add, true, AT, 1);
            c.jcc(C::Le, scan);
            c.jmp(c.no_match);
        });
    }

    /// If a match begins with a loop that takes all it can, and what has to come
    /// behind that is easier to find than where the loop can begin.
    fn anchored_loop(&self) -> Option<AnchoredLoop> {
        let program = self.program;
        // As for `fused_loop`.
        if !program.references.is_empty()
            || program.start != Start::Anywhere
            || self.wide && program.unicode
        {
            return None;
        }
        // Alternatives before the last may only match at the very start.
        let after_saves = |mut at: usize| {
            while matches!(program.ops[at], Op::Save { .. }) {
                at += 1;
            }
            at
        };
        let mut begin = 0;
        while let Op::Split { first, second } | Op::Choose { first, second, .. } =
            program.ops[begin]
            && first as usize == begin + 1
            && second as usize > begin
            && let Op::Assert(Assertion::InputStart) = program.ops[after_saves(first as usize)]
        {
            begin = second as usize;
        }
        let op = after_saves(begin);
        let Op::LoopPossessive {
            class,
            min: min @ 0..=1,
            max: INFINITE,
        } = program.ops[op]
        else {
            return None;
        };
        let unit = match program.ops[after_saves(op + 1)] {
            Op::Assert(Assertion::InputEnd) => None,
            Op::Unit { value, mask } => Some((value, mask)),
            Op::Literal { at, .. } => Some((program.units[at as usize], 0)),
            _ => return None,
        };
        // `required` is a unit that every match has and that is rare.
        if let Some((value, mask)) = unit
            && !program
                .required
                .is_some_and(|r| (r.value, r.mask) == (value, mask) && value <= 0xFF)
        {
            return None;
        }
        // Nothing may lead into the loop but the one way that is replaced.
        let only = (begin + 1..=op).all(|i| !self.flow.label[i])
            && (begin > 0 || !self.flow.label[0])
            && self.flow.from[begin] == u32::from(begin > 0)
            && self.flow.top[op] == Top::Empty
            && (begin..op).all(|i| self.flow.undo[i].is_empty());
        let exact = Classifier::new(&self.class(class), self.wide).exact;
        (only && exact).then_some(AnchoredLoop {
            begin,
            op,
            class,
            min,
            unit,
        })
    }

    /// Finds what has to follow the loop, then how far back the loop's class
    /// goes from there, and goes on behind the loop. That start is the leftmost
    /// one, since a loop from any place before would end before that.
    fn find_behind(&mut self, a: AnchoredLoop, scan: Label) {
        let program = self.program;
        let no = self.no_match;
        let set = self.class(a.class);
        let min = a.min as i32;
        let (start, behind) = (self.label(), self.label());
        if a.begin > 0 {
            // At the start of the input the other alternatives come first.
            self.a.alu(Alu::Cmp, true, AT, BEGIN);
            self.jcc(C::E, start);
        }
        self.bind(behind);
        match a.unit {
            None => self.a.imm(CUR, 0),
            Some((value, mask)) => {
                let mut bytes = ByteSet::default();
                bytes.insert(value as u8);
                bytes.insert((value & !mask) as u8);
                let others = Set {
                    bytes: ByteSet(bytes.0.map(|w| !w)),
                    high: High::All,
                    class: None,
                };
                self.a.lea(CUR, Mem::at(AT, min));
                if min > 0 {
                    self.a.test(true, CUR, CUR);
                    self.jcc(C::G, no);
                }
                self.run(&others, false, INFINITE);
                self.a.test(true, CUR, CUR);
                self.jcc(C::E, no);
            }
        }
        // `CUR` stays at the end of the loop.
        self.a.mov(START, CUR);
        self.run_back(&set);
        self.a.store(field(offset_of!(Context, loop_end)), CUR);
        if min > 0 {
            let none = self.label();
            self.a.alu(Alu::Cmp, true, START, CUR);
            self.jcc(C::E, none);
            self.later(move |c| {
                c.bind(none);
                if a.unit.is_none() {
                    c.jmp(no);
                    return;
                }
                c.a.lea(AT, Mem::at(CUR, 1));
                c.jmp(scan);
            });
        }
        self.reset_groups();
        for i in a.begin..a.op {
            if let Op::Save { register: r } = program.ops[i] {
                self.a.mov32(RAX, START);
                self.a.alu(Alu::Sub, false, RAX, BEGIN);
                self.a.store32(register(r), RAX);
            }
        }
        self.a.mov(AT, CUR);
        self.flow.label[a.op + 1] = true;
        let next = self.ops[a.op + 1];
        self.jmp(next);
        // The code for any start follows.
        self.bind(start);
        if a.begin > 0 {
            self.a.store(field(offset_of!(Context, loop_end)), AT);
            self.allows(&program.first, AT, 0, false, &Filter::ANY, behind);
        }
    }

    /// Moves `START` back over units in the set, to `AT` at most.
    fn run_back(&mut self, set: &Set<'a>) {
        let k = Classifier::new(set, self.wide);
        let units = k.units();
        let (few, all, done, end) = (self.label(), self.label(), self.label(), self.label());
        let again = self.here();
        self.a.lea(RAX, Mem::at(START, -units));
        self.a.alu(Alu::Cmp, true, RAX, BEGIN);
        self.jcc(C::L, few);
        let m = self.unit(START, -units);
        self.classify(&k, m, false);
        self.a.test(false, RDX, RDX);
        self.jcc(C::E, all);
        self.a.bsr32(RDX, RDX);
        if k.lanes == Lanes::Words {
            self.a.shift32(5, RDX, 1);
        }
        self.a.lea(START, Mem::idx(START, RDX, 1, 1 - units));
        self.bind(done);
        self.a.alu(Alu::Cmp, true, START, AT);
        self.a.cmov(C::L, START, AT);
        self.bind(end);
        let set = *set;
        self.later(move |c| {
            c.bind(all);
            c.a.alu_imm(Alu::Sub, true, START, units);
            c.poll();
            c.a.alu(Alu::Cmp, true, START, AT);
            c.jcc(C::G, again);
            c.jmp(done);
            // Near the start of the input, one by one.
            c.bind(few);
            let one = c.here();
            c.a.alu(Alu::Cmp, true, START, AT);
            c.jcc(C::Le, done);
            let m = c.unit(START, -1);
            c.load_unit(RAX, m);
            c.is_in(&set, end);
            c.a.alu_imm(Alu::Sub, true, START, 1);
            c.jmp(one);
        });
    }

    /// If the program begins with a loop that takes all it can, over the very
    /// units a match can start with: the loop's op and class.
    pub(super) fn fused_loop(&self) -> Option<(usize, u16)> {
        let program = self.program;
        let hunts_more = match &program.prefilter {
            Prefilter::None => false,
            Prefilter::Pair(..) => true,
            Prefilter::Buckets(b) => b.len > 1,
        };
        // After a failure all starts in the same run are skipped. A back reference
        // can tell them apart.
        if hunts_more
            || !program.references.is_empty()
            || program.start != Start::Anywhere
            || self.wide && program.unicode
            || (self.wide && program.required.is_some_and(|r| r.value > 0xFF))
        {
            return None;
        }
        let saves = program
            .ops
            .iter()
            .take_while(|op| matches!(op, Op::Save { .. }))
            .count();
        let Op::LoopPossessive {
            class,
            min: 1,
            max: INFINITE,
        } = program.ops[saves]
        else {
            return None;
        };
        let set = self.class(class);
        let plain = (0..=saves).all(|i| !self.flow.label[i] && self.flow.undo[i].is_empty());
        (plain && set.is(&program.first) && Classifier::new(&set, self.wide).exact)
            .then_some((saves, class))
    }

    /// Finds the next unit of the class and the end of the run that begins there,
    /// mostly with one vector, and goes on behind the loop at `op`.
    pub(super) fn find_loop(&mut self, op: usize, class: u16) {
        let program = self.program;
        let no = self.no_match;
        let set = self.class(class);
        if let Some(p) = program.required {
            self.find_required(p, no);
        }
        let k = Classifier::new(&set, self.wide);
        let (units, bytes) = (k.units(), k.bytes());
        let [top, plain, near, next, long, found] = std::array::from_fn(|_| self.label());
        self.a.mov(CUR, AT);
        self.bind(top);
        self.a.test(true, CUR, CUR);
        self.jcc(C::E, no);
        let m = self.unit(CUR, 0);
        self.a.lea(RAX, m);
        self.same_page(bytes, near);
        self.bind(plain);
        self.classify(&k, m, false);
        self.a.mov32(RAX, RDX);
        self.a.alu_imm(Alu::Xor, false, RAX, 0xFFFF);
        self.jcc(C::E, next);
        self.a.tzcnt32(RAX, RAX);
        // shrx edx, edx, eax: what is not in the class, from the start on.
        self.a
            .vex(2, 3, false, false, 0xF7, RDX, RAX, Operand::Reg(RDX));
        if k.lanes == Lanes::Words {
            self.a.shift32(5, RAX, 1);
        }
        self.a.alu(Alu::Add, true, CUR, RAX);
        self.jcc(C::Ge, no);
        self.a.mov(START, CUR);
        self.a.test(false, RDX, RDX);
        self.jcc(C::E, long);
        self.a.imm(RAX, 0);
        self.add_lowest(&k);
        self.a.cmov(C::G, CUR, RAX);
        self.bind(found);
        self.a.store(field(offset_of!(Context, loop_end)), CUR);
        self.reset_groups();
        for i in 0..op {
            if let Op::Save { register: r } = program.ops[i] {
                self.a.mov32(RAX, START);
                self.a.alu(Alu::Sub, false, RAX, BEGIN);
                self.a.store32(register(r), RAX);
            }
        }
        self.a.mov(AT, CUR);
        // Both ways to get there know the same; see `greedy`.
        self.flow.label[op + 1] = true;
        let behind = self.ops[op + 1];
        self.jmp(behind);
        self.later(move |c| {
            c.bind(near);
            c.a.alu_imm(Alu::Cmp, true, CUR, -units);
            c.jcc(C::Le, plain);
            // One by one to the start.
            let other = c.label();
            c.load_unit(RAX, m);
            c.is_in(&set, other);
            c.a.mov(START, CUR);
            c.jmp(long);
            c.bind(other);
            c.a.alu_imm(Alu::Add, true, CUR, 1);
            c.jmp(top);
            c.bind(long);
            c.run(&set, true, INFINITE);
            c.jmp(found);
            c.bind(next);
            c.a.alu_imm(Alu::Add, true, CUR, units);
            c.jcc(C::Ge, no);
            // Much that is not in the class is skipped faster.
            c.run(&outside_of(&set), true, INFINITE);
            c.jmp(top);
        });
    }

    /// Goes to `no` if the unit that every match has does not follow `AT`.
    pub(super) fn find_required(&mut self, p: Probe, no: Label) {
        if p.value > 0xFF {
            // Latin-1 has none; in UTF-16 it is not worth it.
            if !self.wide {
                self.jmp(no);
            }
            return;
        }
        let (fine, look) = (self.label(), self.label());
        let at = field(offset_of!(Context, required_at));
        self.a.cmp_mem(AT, at);
        self.jcc(C::Ge, look);
        self.bind(fine);
        self.later(move |c| {
            c.bind(look);
            let mut bytes = ByteSet::default();
            bytes.insert(p.value as u8);
            bytes.insert((p.value & !p.mask) as u8);
            let others = Set {
                bytes: ByteSet(bytes.0.map(|w| !w)),
                high: High::All,
                class: None,
            };
            c.a.mov(CUR, AT);
            c.run(&others, false, INFINITE);
            c.a.test(true, CUR, CUR);
            c.jcc(C::E, no);
            c.a.alu_imm(Alu::Add, true, CUR, 1);
            c.a.store(at, CUR);
            c.jmp(fine);
        });
    }

    /// Groups that nothing may set before the match ends have no text.
    pub(super) fn reset_groups(&mut self) {
        let program = self.program;
        for r in (2..program.slot_count as u32).step_by(2) {
            let live = &self.flow.live[program.entry];
            if live.has(r) || live.has(r + 1) {
                self.a.store_imm(register(r), UNSET as i32);
            }
        }
    }

    /// Moves `AT` to the first position that may be a start, or goes to
    /// `no_match`. `scan` is where this begins. Returns what every start meets
    /// that it finds.
    pub(super) fn find_start(&mut self, scan: Label) -> Filter {
        let program = self.program;
        let no = self.no_match;
        let first = &program.first;
        let mut shown = *first;
        let shift = program.prefilter_shift as i32;
        match &program.prefilter {
            Prefilter::Pair(a, b) => shown = self.find(shift, Hunt::Pair(*a, *b)),
            Prefilter::Buckets(b) if b.len > 1 || shift > 0 => {
                shown = self.find(shift, Hunt::Buckets(b));
            }
            _ => match program.start {
                Start::Word => shown = self.find_word(),
                Start::Line => {
                    let found = self.label();
                    self.a.alu(Alu::Cmp, true, AT, BEGIN);
                    self.jcc(C::E, found);
                    let m = self.unit(AT, -1);
                    self.load_unit(RAX, m);
                    let other = self.label();
                    self.is_in(&newlines(), other);
                    self.jmp(found);
                    self.bind(other);
                    self.a.mov(CUR, AT);
                    let wanted = Set {
                        bytes: ByteSet(newlines().bytes.0.map(|w| !w)),
                        high: High::Ranges(&[(0x100, 0x2027), (0x202A, 0x10_FFFF)]),
                        class: None,
                    };
                    self.run(&wanted, false, INFINITE);
                    self.a.test(true, CUR, CUR);
                    self.jcc(C::E, no);
                    self.a.lea(AT, Mem::at(CUR, 1));
                    self.bind(found);
                    // The scan promises that the filter has accepted this.
                    let next = self.label();
                    self.allows(first, AT, 0, false, &Filter::ANY, next);
                    self.later(move |c| {
                        c.bind(next);
                        c.a.alu_imm(Alu::Add, true, AT, 1);
                        c.jcc(C::Le, scan);
                        c.jmp(c.no_match);
                    });
                }
                _ if *first == Filter::ANY => {}
                _ => {
                    self.a.mov(CUR, AT);
                    self.run(&Set::outside(first), false, INFINITE);
                    self.a.mov(AT, CUR);
                    if !first.end {
                        self.a.test(true, AT, AT);
                        self.jcc(C::E, no);
                    }
                }
            },
        }
        if self.wide && program.unicode {
            // Not between the halves of a pair.
            let (fine, halves) = (self.label(), self.label());
            self.a.test(true, AT, AT);
            self.jcc(C::E, fine);
            let m = self.unit(AT, 0);
            self.load_unit(RAX, m);
            self.a.alu_imm(Alu::And, false, RAX, 0xFC00);
            self.a.alu_imm(Alu::Cmp, false, RAX, 0xDC00);
            self.jcc(C::E, halves);
            self.bind(fine);
            self.later(move |c| {
                c.bind(halves);
                c.a.alu(Alu::Cmp, true, AT, BEGIN);
                c.jcc(C::E, fine);
                let m = c.unit(AT, -1);
                c.load_unit(RAX, m);
                c.a.alu_imm(Alu::And, false, RAX, 0xFC00);
                c.a.alu_imm(Alu::Cmp, false, RAX, 0xD800);
                c.jcc(C::Ne, fine);
                c.a.alu_imm(Alu::Add, true, AT, 1);
                c.jmp(scan);
            });
        }
        if let Some(p) = program.required {
            self.find_required(p, no);
        }
        shown
    }

    /// Moves `AT` to the next place where a word begins with what `first`
    /// allows. Returns what it has made sure of.
    pub(super) fn find_word(&mut self) -> Filter {
        let no = self.no_match;
        let word = words(false);
        let k = Classifier::new(&word, self.wide);
        let first = self.program.first;
        let narrow = (!word.is(&first)).then(|| Set::of_filter(&first));
        let narrow = narrow.map(|s| Classifier::new(&s, self.wide));
        let bits = if k.lanes == Lanes::Words { 2 } else { 1 };
        let (units, bytes) = (k.units(), k.bytes());
        debug_assert!(k.exact && narrow.as_ref().is_none_or(|n| n.exact));
        // `START` has all bits set that belong to a word character before `CUR`.
        let [top, plain, near, next, one, found] = std::array::from_fn(|_| self.label());
        self.a.mov(CUR, AT);
        self.a.imm(START, 0);
        self.a.alu(Alu::Cmp, true, AT, BEGIN);
        self.jcc(C::E, top);
        let m = self.unit(AT, -1);
        self.load_unit(RAX, m);
        self.is_in(&word, top);
        self.a.imm(START, u64::MAX);
        self.bind(top);
        self.a.test(true, CUR, CUR);
        self.jcc(C::E, no);
        let m = self.unit(CUR, 0);
        self.a.lea(RAX, m);
        self.same_page(bytes, near);
        self.bind(plain);
        let same = |n: &Classifier| (n.lanes == Lanes::Words) == (k.lanes == Lanes::Words);
        let narrow = narrow.filter(same);
        let shown = if narrow.is_some() {
            first
        } else {
            word.filter()
        };
        if let Some(n) = &narrow {
            self.classify(n, m, false);
            // The complement of the starts so far.
            self.a.mov32(RAX, RDX);
            self.classify(&k, m, false);
        } else {
            self.classify(&k, m, false);
            self.a.mov32(RAX, RDX);
        }
        // `edx` has the units that are no word characters, `eax` those that
        // cannot begin one. One is a start if the one before is no word character.
        self.a.alu_imm(Alu::Xor, false, RAX, 0xFFFF);
        self.a.alu_imm(Alu::Xor, false, RDX, 0xFFFF);
        // edx: word characters; shifted, with the one before the first.
        self.a.store32(field(SPILL), RDX);
        self.a.shift32(4, RDX, bits);
        self.a
            .alu_imm(Alu::And, false, START, if bits == 2 { 3 } else { 1 });
        self.a.alu(Alu::Or, false, RDX, START);
        // andn eax, edx, eax
        self.a
            .vex(2, 0, false, false, 0xF2, RAX, RDX, Operand::Reg(RAX));
        self.a.test(false, RAX, RAX);
        self.jcc(C::E, next);
        self.a.mov32(RDX, RAX);
        self.add_lowest(&k);
        self.jcc(C::Ge, no);
        self.bind(found);
        self.a.mov(AT, CUR);
        self.later(move |c| {
            c.bind(next);
            // Whether the last unit was a word character.
            c.a.load32(START, field(SPILL));
            c.a.shift32(5, START, 15);
            c.a.neg32(START);
            c.a.alu_imm(Alu::Add, true, CUR, units);
            c.jcc(C::L, top);
            c.jmp(c.no_match);
            c.bind(near);
            c.a.alu_imm(Alu::Cmp, true, CUR, -units);
            c.jcc(C::Le, plain);
            // The last few units one by one.
            c.bind(one);
            let (inside, outside) = (c.label(), c.label());
            c.load_unit(RAX, m);
            c.is_in(&word, outside);
            c.a.test(false, START, START);
            c.jcc(C::Ne, inside);
            c.load_unit(RAX, m);
            c.is_in(&Set::of_filter(&shown), inside);
            c.jmp(found);
            c.bind(inside);
            c.a.imm(START, u64::MAX);
            c.a.alu_imm(Alu::Add, true, CUR, 1);
            c.jcc(C::L, one);
            c.jmp(c.no_match);
            c.bind(outside);
            c.a.imm(START, 0);
            c.a.alu_imm(Alu::Add, true, CUR, 1);
            c.jcc(C::L, one);
            c.jmp(c.no_match);
        });
        shown
    }

    /// Moves `AT` to a position `shift` behind the next hit. Returns what is
    /// known there.
    pub(super) fn find(&mut self, shift: i32, hunt: Hunt<'a>) -> Filter {
        let shown = if shift == 0 {
            let first = hunt.sets().into_iter().find(|s| s.0 == 0);
            first.map_or(unknown_but_there(), |s| s.1.filter())
        } else {
            Filter::ANY
        };
        let no = self.no_match;
        let reach = hunt.reach();
        if !self.wide && hunt.is_wide() {
            self.jmp(no);
            return shown;
        }
        let pairs = matches!(hunt, Hunt::Pair(..));
        let words = self.wide && pairs;
        let units = if words { 8 } else { 16 };
        let bytes = (units + reach) * i32::from(self.scale);
        self.a.mov(CUR, AT);
        if shift != 0 {
            self.a.alu_imm(Alu::Sub, true, CUR, shift);
            self.a.alu(Alu::Cmp, true, CUR, BEGIN);
            self.a.cmov(C::L, CUR, BEGIN);
        }
        let [top, load, near, next] = std::array::from_fn(|_| self.label());
        self.bind(top);
        self.a.alu_imm(Alu::Cmp, true, CUR, -reach);
        self.jcc(C::Ge, no);
        let m = self.unit(CUR, 0);
        self.a.lea(RAX, m);
        self.same_page(bytes, near);
        self.bind(load);
        self.hits(&hunt, false);
        self.a.test(false, RDX, RDX);
        self.jcc(C::E, next);
        self.a.tzcnt32(RDX, RDX);
        if words {
            self.a.shift32(5, RDX, 1);
        }
        self.a.alu(Alu::Add, true, CUR, RDX);
        self.a.alu_imm(Alu::Cmp, true, CUR, -reach);
        self.jcc(C::Ge, no);
        let found = self.here();
        self.a.lea(AT, Mem::at(CUR, shift));
        if shift != 0 {
            self.a.test(true, AT, AT);
            self.jcc(C::G, no);
        }
        self.later(move |c| {
            c.bind(next);
            c.a.alu_imm(Alu::Add, true, CUR, units);
            // Long inputs by 32 bytes.
            c.a.alu_imm(Alu::Cmp, true, CUR, -(reach + 4 * units));
            c.jcc(C::G, top);
            c.a.store(field(COUNTER), CUR);
            c.load_hunt(&hunt);
            let again = c.here();
            c.hits(&hunt, true);
            c.a.test(false, RDX, RDX);
            let hit = c.label();
            c.jcc(C::Ne, hit);
            c.a.alu_imm(Alu::Add, true, CUR, 2 * units);
            c.a.alu_imm(Alu::Cmp, true, CUR, -(reach + 2 * units));
            c.jcc(C::Le, again);
            c.pay();
            c.zero_upper();
            c.jmp(top);
            c.bind(hit);
            c.zero_upper();
            c.pay_kept();
            c.a.tzcnt32(RDX, RDX);
            if words {
                c.a.shift32(5, RDX, 1);
            }
            c.a.alu(Alu::Add, true, CUR, RDX);
            c.jmp(found);
            // The vectors may reach into the next page.
            c.bind(near);
            c.a.alu_imm(Alu::Cmp, true, CUR, -(units + reach));
            c.jcc(C::Le, load);
            let miss = c.label();
            for (offset, set) in hunt.sets() {
                let m = c.unit(CUR, offset);
                c.load_unit(RAX, m);
                match set {
                    Element::Unit(value, mask) => {
                        if mask != 0 {
                            c.a.alu_imm(Alu::Or, false, RAX, mask.into());
                        }
                        c.a.alu_imm(Alu::Cmp, false, RAX, value.into());
                        c.jcc(C::Ne, miss);
                    }
                    Element::Set(set) => c.is_in(&set, miss),
                }
            }
            c.jmp(found);
            c.bind(miss);
            c.a.alu_imm(Alu::Add, true, CUR, 1);
            c.jmp(top);
        });
        shown
    }

    /// Loads the constants of `hits` for 32 bytes.
    pub(super) fn load_hunt(&mut self, hunt: &Hunt) {
        for (i, constant) in hunt.constants(self.wide).into_iter().enumerate() {
            let to = CONSTANTS + i as u8;
            let at = self.a.vex(2, 1, false, true, 0x5A, to, 0, Operand::Code);
            self.patches.push((at, constant));
        }
    }

    /// Sets a bit in `edx` for each lane byte of the vector at `CUR` where the
    /// hunt has a hit. Bytes that are no lanes come out as 0.
    pub(super) fn hits(&mut self, hunt: &Hunt, long: bool) {
        let constants = hunt.constants(self.wide);
        let with = |c: &mut Compiler, map, op, dst, src, constant: usize| {
            if long {
                let last = Operand::Reg(CONSTANTS + constant as u8);
                c.a.vex(map, 1, false, true, op, dst, src, last);
            } else {
                let at = c.a.vex(map, 1, false, false, op, dst, src, Operand::Code);
                c.patches.push((at, constants[constant]));
            }
        };
        let reg = |a: &mut Asm, map, op, dst, src, last| {
            a.vex(map, 1, false, long, op, dst, src, Operand::Reg(last));
        };
        match hunt {
            Hunt::Pair(p, q) => {
                let same = p.offset == q.offset && p.value == q.value;
                let equal = if self.wide { 0x75 } else { 0x74 };
                for (i, x) in [p, q].into_iter().enumerate() {
                    if same && i == 1 {
                        break;
                    }
                    let m = Operand::Mem(self.unit(CUR, x.offset.into()));
                    let i8 = i as u8;
                    self.a.vex(1, 2, false, long, 0x6F, i8, 0, m);
                    if x.mask != 0 {
                        with(self, 1, 0xEB, i8, i8, 2 * i + 1);
                    }
                    with(self, 1, equal, i8, i8, 2 * i);
                }
                if !same {
                    reg(&mut self.a, 1, 0xDB, 0, 0, 1);
                }
                self.a.vex(1, 1, false, long, 0xD7, RDX, 0, Operand::Reg(0));
            }
            Hunt::Buckets(_) => {
                // 0: what is left; 1: units; 2: high nibbles; 3, 4: tables.
                for i in 0..hunt.len() {
                    let m = self.unit(CUR, i as i32);
                    self.a.vex(1, 2, false, long, 0x6F, 1, 0, Operand::Mem(m));
                    if self.wide {
                        let step = if long { 32 } else { 16 };
                        let m = Mem {
                            disp: m.disp + step,
                            ..m
                        };
                        self.a.vex(1, 2, false, long, 0x6F, 2, 0, Operand::Mem(m));
                        with(self, 2, 0x3A, 1, 1, 1);
                        with(self, 2, 0x3A, 2, 2, 1);
                        reg(&mut self.a, 1, 0x67, 1, 1, 2);
                        if long {
                            self.a.quarters_in_order(1);
                        }
                    }
                    self.a.words_down_4(2, 1, long);
                    with(self, 1, 0xDB, 1, 1, 0);
                    with(self, 1, 0xDB, 2, 2, 0);
                    for (k, reg_of) in [(0, 3u8), (1, 4)] {
                        // A move of a constant, which is an `or` with itself in
                        // the long form.
                        let constant = 2 + 2 * i + k;
                        if long {
                            let from = CONSTANTS + constant as u8;
                            reg(&mut self.a, 1, 0xEB, reg_of, from, from);
                        } else {
                            let at = self
                                .a
                                .vex(1, 2, false, false, 0x6F, reg_of, 0, Operand::Code);
                            self.patches.push((at, constants[constant]));
                        }
                    }
                    reg(&mut self.a, 2, 0x00, 3, 3, 1);
                    reg(&mut self.a, 2, 0x00, 4, 4, 2);
                    reg(&mut self.a, 1, 0xDB, 3, 3, 4);
                    if i == 0 {
                        reg(&mut self.a, 1, 0xEB, 0, 3, 3);
                    } else {
                        reg(&mut self.a, 1, 0xDB, 0, 0, 3);
                    }
                }
                reg(&mut self.a, 1, 0xEF, 1, 1, 1);
                reg(&mut self.a, 1, 0x74, 0, 0, 1);
                self.a.vex(1, 1, false, long, 0xD7, RDX, 0, Operand::Reg(0));
                self.a
                    .alu_imm(Alu::Xor, false, RDX, if long { -1 } else { 0xFFFF });
            }
        }
    }
}
