//! The code of each op, and what goes on where something was pushed.

use super::*;

impl<'a> Compiler<'a> {
    // ---- ops ---------------------------------------------------------------------

    /// Leaves for op `to`, whose state is `state` if nothing else leads there.
    pub(super) fn leave(&mut self, to: u32, state: State) -> Label {
        debug_assert!(state.ahead == 0);
        if self.flow.from[to as usize] == 1 {
            self.known.insert(to as usize, state);
        }
        self.ops[to as usize]
    }

    /// The position `ahead` of `AT` as registers have it, in `eax`.
    pub(super) fn position(&mut self, ahead: i32) {
        self.a.lea32(RAX, Mem::at(AT, ahead));
        self.a.alu(Alu::Sub, false, RAX, BEGIN);
    }

    /// Writes code for op `at` and perhaps some after it; returns the next.
    pub(super) fn op(&mut self, at: usize) -> Option<usize> {
        let program = self.program;
        let entry = program.entry;
        let after = at + 1;
        let skipped = at < entry && self.flow.from[at] == 0;
        if self.flow.top[at] == Top::Unseen || skipped {
            self.bind(self.ops[at]);
            return Some(after);
        }
        if self.flow.label[at] || at == entry {
            self.settle();
            self.bind(self.ops[at]);
            self.state = self.known.remove(&at).unwrap_or_default();
        } else {
            self.bind(self.ops[at]);
        }
        let back = self.flow.back[at];
        let fail = self.fail(at);
        match program.ops[at] {
            Op::Match => {
                // Each pair is written at once, as it is read in one go soon:
                // a processor has to wait if a value comes from two writes.
                const OUT: u8 = CUR;
                self.position(self.state.ahead);
                self.a.load(OUT, field(offset_of!(Context, out)));
                self.a.alu(Alu::Sub, false, START, BEGIN);
                self.a.shl(RAX, 32);
                self.a.alu(Alu::Or, true, RAX, START);
                self.a.store(Mem::at(OUT, 0), RAX);
                for r in (2..program.slot_count as u32).step_by(2) {
                    self.a.load32(RAX, register(r + 1));
                    self.a.load32(RDX, register(r));
                    self.a.shl(RAX, 32);
                    self.a.alu(Alu::Or, true, RAX, RDX);
                    self.a.store(Mem::at(OUT, 4 * r as i32), RAX);
                }
                self.a.imm(RAX, opon_regexp::native::MATCH.into());
                self.return_out();
            }
            Op::Fail => self.jmp(fail),
            Op::Unit { .. }
            | Op::Literal { .. }
            | Op::LiteralUtf16 { .. }
            | Op::LiteralMasked { back: false, .. }
            | Op::Set { .. }
            | Op::Save { .. } => return Some(self.stretch(at)),
            Op::SetAny {
                wide, back: false, ..
            } if !(wide && self.wide) => return Some(self.stretch(at)),
            Op::SetRun { class, count } => {
                if count <= 16 {
                    return Some(self.stretch(at));
                }
                let set = self.class(class);
                self.settle();
                self.a.mov(CUR, AT);
                self.need(i32::try_from(count).ok()?, fail);
                self.run(&set, true, INFINITE);
                self.a.alu_imm(Alu::Add, true, AT, count as i32);
                self.a.alu(Alu::Cmp, true, CUR, AT);
                self.jcc(C::L, fail);
                self.state = State {
                    before: set.filter(),
                    ..State::default()
                };
            }
            Op::LiteralMasked { at: from, len, .. } => {
                let from = from as usize;
                let elements: Vec<Element> = program.units[from..from + 2 * len as usize]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|u| Element::Unit(u[0], u[1]))
                    .collect();
                let len = i32::try_from(len).ok()?;
                self.a.lea(RAX, Mem::at(AT, -len));
                self.a.alu(Alu::Cmp, true, RAX, BEGIN);
                self.jcc(C::L, fail);
                self.elements(&elements, -len, fail, true);
                self.a.alu_imm(Alu::Sub, true, AT, len);
                self.state = State::default();
            }
            Op::SetAny { class, wide, back } => {
                let set = self.class(class);
                self.settle();
                if back {
                    self.step_back(&set, AT, wide, fail);
                } else {
                    self.step(&set, AT, fail);
                }
                self.state = State::default();
            }
            Op::LoopPossessive { class, min, max } => {
                self.greedy(at, class, None, min, max)?;
            }
            Op::LoopGreedy {
                class,
                filter,
                min,
                max,
            } => self.greedy(at, class, Some(filter), min, max)?,
            Op::LoopLazy {
                class,
                filter,
                min,
                max,
            } => self.lazy(at, class, filter, min, max)?,
            Op::Loop {
                shape,
                class,
                filter,
                min,
                max,
            } => {
                let wide = shape.wide && self.wide;
                match shape.kind {
                    _ if wide || shape.back => {
                        self.slow_loop(at, wide, shape.back, shape.kind, class, filter, min, max)?;
                    }
                    LoopKind::Possessive => self.greedy(at, class, None, min, max)?,
                    LoopKind::Greedy => self.greedy(at, class, Some(filter), min, max)?,
                    LoopKind::Lazy => self.lazy(at, class, filter, min, max)?,
                }
            }
            Op::Jump { to } => {
                self.settle();
                if to as usize <= at {
                    self.poll();
                }
                let state = self.state.clone();
                let to = self.leave(to, state);
                self.jmp(to);
            }
            Op::Split { first, second } => {
                self.choose(at, first, second, &Filter::ANY, &Filter::ANY, back);
            }
            Op::Choose {
                first,
                second,
                filter,
                back,
            } => {
                let filter = usize::from(filter);
                let (a, b) = (&program.filters[filter], &program.filters[filter + 1]);
                self.choose(at, first, second, a, b, back);
            }
            Op::Clear { from, to } => {
                self.push_undo(at);
                for r in (from..to).step_by(2) {
                    self.a.store_imm(register(r), UNSET as i32);
                }
            }
            Op::Progress { register: r } => {
                self.position(self.state.ahead);
                self.a.cmp32_mem(RAX, register(r));
                self.jcc(C::E, fail);
            }
            Op::CounterInit { counter } => {
                let c = &program.counters[usize::from(counter)];
                self.push_undo(at);
                self.a.store32_imm(register(c.register), 0);
            }
            Op::CounterLoop { counter } => {
                let c = &program.counters[usize::from(counter)];
                self.settle();
                let state = State::default();
                let body = self.leave(c.body, state.clone());
                let exit = self.leave(c.exit, state);
                self.a.load32(RAX, register(c.register));
                if c.min > 0 {
                    self.a.alu_imm(Alu::Cmp, false, RAX, c.min as i32);
                    self.jcc(C::B, body);
                }
                if c.max != INFINITE {
                    self.a.alu_imm(Alu::Cmp, false, RAX, c.max as i32);
                    self.jcc(C::Ae, exit);
                }
                self.push_choice(at);
                self.jmp(if c.greedy { body } else { exit });
            }
            Op::CounterEnter { counter } => {
                let c = &program.counters[usize::from(counter)];
                self.push_undo(at);
                self.a.load32(RAX, register(c.register));
                self.a.alu_imm(Alu::Add, false, RAX, 1);
                self.a.store32(register(c.register), RAX);
                if c.position != UNSET {
                    self.position(self.state.ahead);
                    self.a.store32(register(c.position), RAX);
                }
            }
            Op::CounterProgress { counter } => {
                let c = &program.counters[usize::from(counter)];
                let moved = self.label();
                self.position(self.state.ahead);
                self.a.cmp32_mem(RAX, register(c.position));
                self.jcc(C::Ne, moved);
                self.a.cmp_mem32_imm(register(c.register), c.min as i32);
                self.jcc(C::A, fail);
                self.bind(moved);
            }
            Op::Look { register: r, .. } => {
                self.push_undo(at);
                self.settle();
                self.looks.insert(at, self.state.clone());
                if self.flow.look_pushes[at] {
                    self.store_height(r);
                }
                self.a.store32(register(r + 1), AT);
            }
            Op::LookEnd { register: r, .. } => {
                let look = self.flow.look[at] as usize;
                if self.flow.look_pushes[look] {
                    self.load_height(r);
                }
                self.a.load_i32(AT, register(r + 1));
                self.state = self.looks.remove(&look).unwrap_or_default();
            }
            Op::LookNot {
                register: r,
                after: exit,
                ..
            } => {
                self.push_undo(at);
                self.settle();
                if self.flow.look_pushes[at] {
                    self.store_height(r);
                }
                self.push_choice(at);
                let state = self.state.clone();
                self.leave(exit, state);
            }
            Op::LookNotEnd { register: r } => {
                let look = self.flow.look[at] as usize;
                if self.flow.look_pushes[look] {
                    self.load_height(r);
                } else {
                    self.a.alu_imm(Alu::Sub, true, SP, 8);
                }
                let out = self.fail_to(self.flow.top_with_undo(look));
                self.jmp(out);
            }
            Op::BackReference {
                target,
                ignore_case,
                back,
            } => {
                self.settle();
                let done = self.label();
                let groups = &program.references[usize::from(target)];
                if let [group] = groups[..]
                    && !(ignore_case || back || self.wide && program.unicode)
                {
                    self.same_unit(at, group, fail, done);
                } else {
                    self.same_text(at, fail);
                }
                self.bind(done);
                self.state = State::default();
            }
            Op::Assert(a) => {
                let follow = program.follow(after, back);
                self.assert(a, &follow, back, fail);
            }
        }
        Some(after)
    }

    /// The back reference `at` by a call.
    pub(super) fn same_text(&mut self, at: usize, fail: Label) {
        self.call_rust(back_reference as *const () as usize, false, |a| {
            a.mov(RDX, AT);
            a.mov(RDI, CTX);
            a.imm(RSI, at as u64);
        });
        self.a.alu_imm(Alu::Cmp, true, RAX, 1);
        self.jcc(C::E, fail);
        self.a.mov(AT, RAX);
    }

    /// The same for one group, without a call if its text is a single unit.
    pub(super) fn same_unit(&mut self, at: usize, group: u32, fail: Label, done: Label) {
        let slow = self.label();
        // A group that has not ended counts as unset, and then all is well.
        self.a.load32(RAX, register(2 * group));
        self.a.load32(RDX, register(2 * group + 1));
        self.a.alu_imm(Alu::Cmp, false, RAX, UNSET as i32);
        self.jcc(C::E, done);
        self.a.alu_imm(Alu::Cmp, false, RDX, UNSET as i32);
        self.jcc(C::E, done);
        self.a.alu(Alu::Sub, false, RDX, RAX);
        self.a.alu_imm(Alu::Cmp, false, RDX, 1);
        self.jcc(C::Ne, slow);
        self.a.test(true, AT, AT);
        self.jcc(C::Ge, fail);
        self.a.alu(Alu::Add, true, RAX, BEGIN);
        let (theirs, ours) = (self.unit(RAX, 0), self.unit(AT, 0));
        self.load_unit(RAX, theirs);
        self.load_unit(RDX, ours);
        self.a.alu(Alu::Cmp, false, RAX, RDX);
        self.jcc(C::Ne, fail);
        self.a.alu_imm(Alu::Add, true, AT, 1);
        self.later(move |c| {
            c.bind(slow);
            c.same_text(at, fail);
            c.jmp(done);
        });
    }

    pub(super) fn store_height(&mut self, r: u32) {
        self.a.mov(RAX, SP);
        self.a
            .alu_mem(Alu::Sub, true, RAX, field(offset_of!(Context, stack)));
        self.a.store32(register(r), RAX);
    }
    pub(super) fn load_height(&mut self, r: u32) {
        self.a.load32(SP, register(r));
        self.a
            .alu_mem(Alu::Add, true, SP, field(offset_of!(Context, stack)));
    }

    pub(super) fn class(&self, id: u16) -> Set<'a> {
        Set::of_class(&self.program.classes[usize::from(id)])
    }

    // ---- stretches of fixed length -----------------------------------------------

    /// Ops from `start` on that take a fixed number of units each, all tested
    /// together. What they save comes afterwards, when nothing can fail.
    pub(super) fn stretch(&mut self, start: usize) -> usize {
        let program = self.program;
        let mut elements: Vec<Element<'a>> = Vec::new();
        let mut saves = Vec::new();
        let mut at = start;
        loop {
            if at != start && (self.flow.label[at] || at == program.entry) {
                break;
            }
            let mut more: Vec<Element<'a>> = Vec::new();
            let units = |from: u32, len: u32| &program.units[from as usize..][..len as usize];
            match program.ops[at] {
                Op::Unit { value, mask } => more.push(Element::Unit(value, mask)),
                Op::Literal { at, len } | Op::LiteralUtf16 { at, len } => {
                    more.extend(units(at, len).iter().map(|&u| Element::Unit(u, 0)));
                }
                Op::LiteralMasked {
                    at,
                    len,
                    back: false,
                } => {
                    let (pairs, _) = units(at, 2 * len).as_chunks::<2>();
                    more.extend(pairs.iter().map(|u| Element::Unit(u[0], u[1])));
                }
                Op::Set { class } => more.push(Element::Set(self.class(class))),
                Op::SetAny {
                    class,
                    wide,
                    back: false,
                } if !(wide && self.wide) => more.push(Element::Set(self.class(class))),
                Op::SetRun { class, count } if count <= 16 => {
                    more.resize(count as usize, Element::Set(self.class(class)));
                }
                Op::Save { register } => {
                    saves.push((at, register, elements.len() as i32));
                }
                _ => break,
            }
            if !elements.is_empty() && elements.len() + more.len() > MAX_STRETCH {
                break;
            }
            elements.append(&mut more);
            at += 1;
        }
        let fail = self.fail(start);
        let count = elements.len() as i32;
        if count > 0 {
            self.need(count, fail);
            let ahead = self.state.ahead;
            self.elements(&elements, ahead, fail, false);
        }
        for (op, r, offset) in saves {
            self.push_undo(op);
            self.position(self.state.ahead + offset);
            self.a.store32(register(r), RAX);
        }
        if let Some(last) = elements.last() {
            self.state.ahead += count;
            self.state.checked = (self.state.checked - count).max(0);
            self.state.next = if self.state.checked > 0 {
                unknown_but_there()
            } else {
                Filter::ANY
            };
            self.state.before = last.filter();
        }
        at
    }

    /// Tests units that exist, the first `disp` behind `AT`. `back` if nothing is
    /// known about them.
    pub(super) fn elements(&mut self, elements: &[Element<'a>], disp: i32, no: Label, back: bool) {
        let window = if self.wide { 8 } else { 16 };
        let mut i = 0;
        while i < elements.len() {
            let here = &elements[i..elements.len().min(i + window)];
            let sets = here.iter().filter(|e| matches!(e, Element::Set(_)));
            if sets.count() >= 3
                && let Some(ranges) = self.element_ranges(here)
            {
                let inside = i + window <= elements.len()
                    || !back && self.state.checked as usize >= i + window;
                self.shape(here, &ranges, disp + i as i32, no, inside);
                i += here.len();
                continue;
            }
            match elements[i] {
                Element::Unit(..) => {
                    let run: Vec<(u16, u16)> = elements[i..]
                        .iter()
                        .map_while(|e| match *e {
                            Element::Unit(value, mask) => Some((value, mask)),
                            Element::Set(_) => None,
                        })
                        .collect();
                    // A single one that is known needs no test.
                    let skip = run.len() == 1 && i == 0 && !back && {
                        let mut bytes = ByteSet::default();
                        if let Ok(b) = u8::try_from(run[0].0) {
                            bytes.insert(b);
                            bytes.insert(b & !run[0].1 as u8);
                        }
                        let set = Set {
                            bytes,
                            high: High::None,
                            class: None,
                        };
                        set.covers(&self.state.next)
                    };
                    if !skip {
                        self.literal(&run, disp + i as i32, no);
                    }
                    i += run.len();
                }
                Element::Set(set) => {
                    if i > 0 || back || !set.covers(&self.state.next) {
                        let m = self.unit(AT, disp + i as i32);
                        self.test(&set, m, no);
                    }
                    i += 1;
                }
            }
        }
    }

    /// The ranges of each element if there are few.
    pub(super) fn element_ranges(&self, elements: &[Element<'a>]) -> Option<Vec<Vec<(u16, u16)>>> {
        elements
            .iter()
            .map(|e| {
                let ranges = match *e {
                    Element::Unit(value, 0) => vec![(value, value)],
                    Element::Unit(value, mask) => {
                        vec![(value & !mask, value & !mask), (value, value)]
                    }
                    Element::Set(set) => set.ranges(self.wide)?,
                };
                let fits = self.wide || ranges.iter().all(|r| r.1 <= 0xFF);
                (fits && (1..=3).contains(&ranges.len())).then_some(ranges)
            })
            .collect()
    }

    /// Tests up to a vector of units, each against ranges of its own.
    pub(super) fn shape(
        &mut self,
        elements: &[Element<'a>],
        ranges: &[Vec<(u16, u16)>],
        disp: i32,
        no: Label,
        inside: bool,
    ) {
        let m = self.unit(AT, disp);
        let (apart, on, done) = (self.label(), self.label(), self.label());
        if !inside {
            self.a.lea(RAX, m);
            self.same_page(16, apart);
        }
        self.bind(on);
        self.a.vex(1, 2, false, false, 0x6F, 0, 0, Operand::Mem(m));
        let rounds = ranges.iter().map(Vec::len).max().unwrap_or(1);
        for round in 0..rounds {
            // What lies behind the last element is always right.
            let (mut from, mut span) = ([0u8; 16], [0xFFu8; 16]);
            for (i, r) in ranges.iter().enumerate() {
                let (a, b) = r[round.min(r.len() - 1)];
                if self.wide {
                    from[2 * i..2 * i + 2].copy_from_slice(&a.to_le_bytes());
                    span[2 * i..2 * i + 2].copy_from_slice(&(b - a).to_le_bytes());
                } else {
                    from[i] = a as u8;
                    span[i] = (b - a) as u8;
                }
            }
            let (sub, map, min, equal) = if self.wide {
                (0xF9, 2, 0x3A, 0x75)
            } else {
                (0xF8, 1, 0xDA, 0x74)
            };
            let at = self.a.vex(1, 1, false, false, sub, 1, 0, Operand::Code);
            self.patches.push((at, from));
            let at = self.a.vex(map, 1, false, false, min, 2, 1, Operand::Code);
            self.patches.push((at, span));
            let to = if round == 0 { 3 } else { 1 };
            self.a
                .vex(1, 1, false, false, equal, to, 1, Operand::Reg(2));
            if round > 0 {
                self.a.vex(1, 1, false, false, 0xEB, 3, 3, Operand::Reg(1));
            }
        }
        self.a
            .vex(1, 1, false, false, 0xD7, RDX, 0, Operand::Reg(3));
        self.a.alu_imm(Alu::Cmp, false, RDX, 0xFFFF);
        self.jcc(C::Ne, no);
        self.bind(done);
        if !inside {
            let elements = elements.to_vec();
            self.later(move |c| {
                c.bind(apart);
                for (i, e) in elements.iter().enumerate() {
                    let m = c.unit(AT, disp + i as i32);
                    match *e {
                        Element::Unit(value, mask) => {
                            c.literal(&[(value, mask)], disp + i as i32, no)
                        }
                        Element::Set(set) => c.test(&set, m, no),
                    }
                }
                c.jmp(done);
            });
        }
    }

    /// Compares units with `x | mask == value`.
    pub(super) fn literal(&mut self, units: &[(u16, u16)], disp: i32, no: Label) {
        let (mut values, mut masks) = (Vec::new(), Vec::new());
        for &(value, mask) in units {
            if self.wide {
                values.extend(value.to_le_bytes());
                masks.extend(mask.to_le_bytes());
            } else if value <= 0xFF {
                values.push(value as u8);
                masks.push(mask as u8);
            } else if value & !mask <= 0xFF {
                // Only the form without the bit is in Latin-1.
                values.push((value & !mask) as u8);
                masks.push(0);
            } else {
                self.jmp(no);
                return;
            }
        }
        let base = disp * i32::from(self.scale);
        let len = values.len();
        let mut i = 0;
        while i < len {
            // The last piece may overlap the one before.
            let left = len - i;
            let size = match left {
                8.. => 8,
                5..=7 if len >= 8 => 8,
                4..=7 => 4,
                3 if len >= 4 => 4,
                2..=3 => 2,
                _ => 1,
            };
            let from = i.min(len - size);
            let m = Mem::idx(END, AT, self.scale, base + from as i32);
            let number = |b: &[u8]| {
                b[from..from + size]
                    .iter()
                    .rev()
                    .fold(0u64, |n, &b| n << 8 | u64::from(b))
            };
            let (value, mask) = (number(&values), number(&masks));
            match size {
                8 => {
                    self.a.load(RAX, m);
                    if mask != 0 {
                        self.a.imm(RDX, mask);
                        self.a.alu(Alu::Or, true, RAX, RDX);
                    }
                    self.a.imm(RDX, value);
                    self.a.alu(Alu::Cmp, true, RAX, RDX);
                }
                4 if mask == 0 => self.a.cmp_mem32_imm(m, value as u32 as i32),
                1 if mask == 0 => self.a.cmp_mem8_imm(m, value as u8),
                _ => {
                    match size {
                        4 => self.a.load32(RAX, m),
                        2 => self.a.load_small(0xB7, RAX, m),
                        _ => self.a.load8(RAX, m),
                    }
                    if mask != 0 {
                        self.a.alu_imm(Alu::Or, false, RAX, mask as u32 as i32);
                    }
                    self.a.alu_imm(Alu::Cmp, false, RAX, value as u32 as i32);
                }
            }
            self.jcc(C::Ne, no);
            i = from + size;
        }
    }

    // ---- alternatives ---------------------------------------------------------------

    pub(super) fn choose(
        &mut self,
        at: usize,
        first: u32,
        second: u32,
        a: &Filter,
        b: &Filter,
        back: bool,
    ) {
        let after = at as u32 + 1;
        self.settle();
        let known = if back {
            self.state.before
        } else {
            self.state.next
        };
        let state = |s: &State, now: Filter| {
            let mut s = s.clone();
            if back {
                s.before = now;
            } else {
                s.next = now;
                if !now.end {
                    s.checked = s.checked.max(1);
                }
            }
            s
        };
        // To the second alternative the first one is no obstacle.
        let direct = self.flow.push[at] == Push::Never;
        let rest = if direct { except(&known, a) } else { known };
        let to_second = state(&self.state, both(&rest, b));
        let to_first = state(&self.state, both(&known, a));
        // The second one tests its own beginning; what is known there has to
        // hold without that.
        let honest = State {
            next: if back { to_second.next } else { rest },
            before: if back { rest } else { to_second.before },
            checked: if back || !rest.end {
                to_second.checked
            } else {
                self.state.checked
            },
            ahead: 0,
        };
        let other = self.leave(second, honest);
        self.allows(a, AT, 0, back, &known, other);
        match self.flow.push[at] {
            Push::Never => {}
            Push::Always => self.push_choice(at),
            Push::Maybe => {
                let only = self.label();
                self.allows(b, AT, 0, back, &both(&known, a), only);
                self.push_choice(at);
                self.bind(only);
            }
        }
        if first as usize <= at {
            self.poll();
        }
        let label = self.leave(first, to_first.clone());
        if first == after {
            self.state = to_first;
        } else {
            self.jmp(label);
        }
    }

    // ---- loops over one class -----------------------------------------------------------

    /// Takes as many units as possible; without a filter, never fewer.
    pub(super) fn greedy(
        &mut self,
        at: usize,
        class: u16,
        filter: Option<u16>,
        min: u32,
        max: u32,
    ) -> Option<()> {
        let set = self.class(class);
        let fail = self.fail(at);
        let after = at as u32 + 1;
        self.settle();
        let (min, bound) = (i32::try_from(min).ok()?, i32::try_from(max));
        self.a.mov(CUR, AT);
        let there = !self.state.next.end;
        self.run(&set, there, max);
        if max != INFINITE {
            // No input is longer.
            let bound = bound.unwrap_or(i32::MAX);
            self.a.lea(RAX, Mem::at(AT, bound));
            self.a.alu(Alu::Cmp, true, CUR, RAX);
            self.a.cmov(C::G, CUR, RAX);
        }
        let taken = min > 0 && set.covers(&self.state.next) && there;
        if min == 1 && !taken {
            self.a.alu(Alu::Cmp, true, CUR, AT);
            self.jcc(C::E, fail);
        } else if min > 1 {
            self.a.lea(RAX, Mem::at(AT, min));
            self.a.alu(Alu::Cmp, true, CUR, RAX);
            self.jcc(C::L, fail);
        }
        let mut before = set.filter();
        if min == 0 {
            before.union(&self.state.before);
        }
        let Some(filter) = filter else {
            self.a.mov(AT, CUR);
            let next = if max == INFINITE {
                Filter {
                    bytes: ByteSet(set.bytes.0.map(|w| !w)),
                    high: !matches!(set.high, High::All),
                    end: true,
                }
            } else {
                Filter::ANY
            };
            self.state = State {
                next,
                before,
                ..State::default()
            };
            let state = self.state.clone();
            self.leave(after, state);
            return Some(());
        };
        let filter = self.program.filters[usize::from(filter)];
        let pushes = self.flow.push[at] != Push::Never;
        // The lowest exit.
        self.a.lea32(RAX, Mem::at(AT, min));
        self.a.store32(Mem::at(SP, 0), RAX);
        let shorter = self.label();
        let again = self.here();
        self.allows(&filter, CUR, 0, false, &Filter::ANY, shorter);
        self.later(move |c| {
            c.bind(shorter);
            c.a.cmp32_mem(CUR, Mem::at(SP, 0));
            c.jcc(C::E, fail);
            c.a.alu_imm(Alu::Sub, true, CUR, 1);
            c.jmp(again);
        });
        if pushes {
            let l = self.resume_label(Site::Choice(at as u32));
            self.push_entry(l, CUR, 8);
            self.a.alu_imm(Alu::Add, true, SP, 16);
            self.slack += 2;
        }
        self.a.mov(AT, CUR);
        self.state = State {
            ahead: 0,
            checked: i32::from(!filter.end),
            next: filter,
            before,
        };
        let state = self.state.clone();
        self.leave(after, state);
        Some(())
    }

    /// Takes `count` units of a set, or fails.
    pub(super) fn exactly(&mut self, set: &Set<'a>, count: i32, fail: Label) {
        if count == 0 {
            return;
        }
        if count <= 16 {
            self.need(count, fail);
            let elements = vec![Element::Set(*set); count as usize];
            let ahead = self.state.ahead;
            self.elements(&elements, ahead, fail, false);
            self.state = State {
                ahead: ahead + count,
                before: set.filter(),
                ..State::default()
            };
            self.settle();
            return;
        }
        self.settle();
        self.need(count, fail);
        self.a.mov(CUR, AT);
        self.run(set, true, INFINITE);
        self.a.alu_imm(Alu::Add, true, AT, count);
        self.a.alu(Alu::Cmp, true, CUR, AT);
        self.jcc(C::L, fail);
        self.state = State {
            before: set.filter(),
            ..State::default()
        };
    }

    /// Takes as few units as possible.
    pub(super) fn lazy(
        &mut self,
        at: usize,
        class: u16,
        filter: u16,
        min: u32,
        max: u32,
    ) -> Option<()> {
        let set = self.class(class);
        let fail = self.fail(at);
        self.settle();
        let filter = self.program.filters[usize::from(filter)];
        let pushes = self.flow.push[at] != Push::Never;
        let bound = if max == INFINITE {
            None
        } else {
            Some(i32::try_from(max - min).ok()?)
        };
        self.exactly(&set, i32::try_from(min).ok()?, fail);
        let words = 1 + i32::from(bound.is_some());
        if let Some(bound) = bound {
            // The highest exit.
            self.a.lea32(RAX, Mem::at(AT, bound));
            self.a.store32(Mem::at(SP, 0), RAX);
        }
        self.a.mov(CUR, AT);
        self.lazy_exit(&set, &filter, bound.is_some(), 0, fail);
        if pushes {
            let l = self.resume_label(Site::Choice(at as u32));
            self.push_entry(l, CUR, 8 * words - 8);
            self.a.alu_imm(Alu::Add, true, SP, 8 * words);
            self.slack += words as usize;
        }
        self.a.mov(AT, CUR);
        let mut before = set.filter();
        before.union(&self.state.before);
        self.state = State {
            ahead: 0,
            checked: i32::from(!filter.end),
            next: filter,
            before,
        };
        let state = self.state.clone();
        self.leave(at as u32 + 1, state);
        Some(())
    }

    /// Moves `CUR` to the first exit of a lazy loop, or goes to `no`. The highest
    /// one is on the stack at `limit` if the loop is `bounded`.
    pub(super) fn lazy_exit(
        &mut self,
        set: &Set<'a>,
        filter: &Filter,
        bounded: bool,
        limit: i32,
        no: Label,
    ) {
        if *filter == Filter::ANY {
            return;
        }
        self.run(&set.without(filter), false, INFINITE);
        if bounded {
            self.a.load_i32(RAX, Mem::at(SP, limit));
            self.a.alu(Alu::Cmp, true, CUR, RAX);
            self.a.cmov(C::G, CUR, RAX);
        }
        self.allows(filter, CUR, 0, false, &Filter::ANY, no);
    }

    /// Goes on where something was pushed.
    pub(super) fn site(&mut self, site: Site) {
        let l = self.resume[&site];
        self.bind(l);
        let program = self.program;
        let at = match site {
            Site::Undo(at) => {
                let registers = std::mem::take(&mut self.flow.undo[at as usize]);
                let words = registers.len() as i32;
                for (i, &r) in registers.iter().enumerate() {
                    self.a.load32(RAX, Mem::at(SP, 8 * (i as i32 - words)));
                    self.a.store32(register(r), RAX);
                }
                self.a.alu_imm(Alu::Sub, true, SP, 8 * words);
                self.flow.undo[at as usize] = registers;
                let fail = self.fail(at as usize);
                self.jmp(fail);
                return;
            }
            Site::Choice(at) => at as usize,
        };
        let simple = |c: &mut Self, to: u32| {
            c.a.load_i32(AT, Mem::at(SP, -8));
            c.a.alu_imm(Alu::Sub, true, SP, 8);
            c.jmp(c.ops[to as usize]);
        };
        match program.ops[at] {
            Op::Split { second, .. } | Op::Choose { second, .. } => simple(self, second),
            Op::CounterLoop { counter } => {
                let c = &program.counters[usize::from(counter)];
                simple(self, if c.greedy { c.exit } else { c.body });
            }
            Op::LookNot { after, .. } => simple(self, after),
            Op::LoopGreedy { filter, .. } => self.resume_greedy(at, filter, None),
            Op::LoopLazy {
                class,
                filter,
                min,
                max,
            } => self.resume_lazy(at, class, filter, min, max),
            Op::Loop {
                shape,
                class,
                filter,
                min,
                max,
            } => {
                let wide = shape.wide && self.wide;
                match shape.kind {
                    LoopKind::Lazy if wide || shape.back => {
                        self.resume_slow_lazy(at, wide, shape.back, class, filter, max != INFINITE);
                    }
                    LoopKind::Lazy => self.resume_lazy(at, class, filter, min, max),
                    _ if wide || shape.back => {
                        self.resume_greedy(at, filter, Some((wide, shape.back)));
                    }
                    _ => self.resume_greedy(at, filter, None),
                }
            }
            _ => unreachable!("only these push an alternative"),
        }
    }

    /// `slow` for loops over code points, or backwards.
    pub(super) fn resume_greedy(&mut self, at: usize, filter: u16, slow: Option<(bool, bool)>) {
        let filter = self.program.filters[usize::from(filter)];
        let (wide, back) = slow.unwrap_or_default();
        self.a.load_i32(CUR, Mem::at(SP, -8));
        self.poll();
        let again = self.here();
        let none = self.label();
        self.a.cmp32_mem(CUR, Mem::at(SP, -16));
        self.jcc(C::E, none);
        self.shorter(wide, back);
        self.allows(&filter, CUR, 0, back, &Filter::ANY, again);
        self.a.store32(Mem::at(SP, -8), CUR);
        self.a.mov(AT, CUR);
        self.jmp(self.ops[at + 1]);
        self.bind(none);
        self.a.alu_imm(Alu::Sub, true, SP, 16);
        let fail = self.fail(at);
        self.jmp(fail);
    }

    pub(super) fn resume_lazy(&mut self, at: usize, class: u16, filter: u16, _min: u32, max: u32) {
        let set = self.class(class);
        let filter = self.program.filters[usize::from(filter)];
        let bounded = max != INFINITE;
        let words = 1 + i32::from(bounded);
        let none = self.label();
        self.a.load_i32(CUR, Mem::at(SP, -8));
        self.poll();
        if bounded {
            self.a.cmp32_mem(CUR, Mem::at(SP, -16));
            self.jcc(C::Ge, none);
        }
        self.a.test(true, CUR, CUR);
        self.jcc(C::E, none);
        let m = self.unit(CUR, 0);
        self.test(&set, m, none);
        self.a.alu_imm(Alu::Add, true, CUR, 1);
        self.lazy_exit(&set, &filter, bounded, -16, none);
        self.a.store32(Mem::at(SP, -8), CUR);
        self.a.mov(AT, CUR);
        self.jmp(self.ops[at + 1]);
        self.bind(none);
        self.a.alu_imm(Alu::Sub, true, SP, 8 * words);
        let fail = self.fail(at);
        self.jmp(fail);
    }

    // ---- code points, and backwards ----------------------------------------------------

    /// Moves `reg`, which is `AT` or `CUR`, over one character of the set.
    pub(super) fn step(&mut self, set: &Set<'a>, reg: u8, no: Label) {
        let (pair, alone, done) = (self.label(), self.label(), self.label());
        self.a.test(true, reg, reg);
        self.jcc(C::Ge, no);
        let m = self.unit(reg, 0);
        self.load_unit(RAX, m);
        self.a.lea32(RDX, Mem::at(RAX, -0xD800));
        self.a.alu_imm(Alu::Cmp, false, RDX, 0x3FF);
        self.jcc(C::Be, pair);
        self.bind(alone);
        self.is_in(set, no);
        self.a.alu_imm(Alu::Add, true, reg, 1);
        self.bind(done);
        let set = *set;
        self.later(move |c| {
            c.bind(pair);
            c.a.alu_imm(Alu::Cmp, true, reg, -1);
            c.jcc(C::Ge, alone);
            let m = c.unit(reg, 1);
            c.load_unit(RDX, m);
            c.a.alu_imm(Alu::Sub, false, RDX, 0xDC00);
            c.a.alu_imm(Alu::Cmp, false, RDX, 0x3FF);
            c.jcc(C::A, alone);
            c.combine();
            c.has_pair(&set, no);
            c.a.alu_imm(Alu::Add, true, reg, 2);
            c.jmp(done);
        });
    }

    /// The same backwards. `wide` if the set has characters of two units.
    pub(super) fn step_back(&mut self, set: &Set<'a>, reg: u8, wide: bool, no: Label) {
        self.a.alu(Alu::Cmp, true, reg, BEGIN);
        self.jcc(C::Le, no);
        let m = self.unit(reg, -1);
        self.load_unit(RAX, m);
        let (pair, alone, done) = (self.label(), self.label(), self.label());
        let wide = wide && self.wide;
        if wide {
            self.a.lea32(RDX, Mem::at(RAX, -0xDC00));
            self.a.alu_imm(Alu::Cmp, false, RDX, 0x3FF);
            self.jcc(C::Be, pair);
        }
        self.bind(alone);
        self.is_in(set, no);
        self.a.alu_imm(Alu::Sub, true, reg, 1);
        self.bind(done);
        if !wide {
            return;
        }
        let set = *set;
        self.later(move |c| {
            c.bind(pair);
            c.a.lea(RDX, Mem::at(reg, -1));
            c.a.alu(Alu::Cmp, true, RDX, BEGIN);
            c.jcc(C::Le, alone);
            let m = c.unit(reg, -2);
            c.load_unit(RDX, m);
            c.a.alu_imm(Alu::Sub, false, RDX, 0xD800);
            c.a.alu_imm(Alu::Cmp, false, RDX, 0x3FF);
            c.jcc(C::A, alone);
            // eax: the second half; edx: the first one without its mark.
            c.a.lea32(RAX, Mem::at(RAX, -0xDC00));
            c.a.shift32(4, RDX, 10);
            c.a.alu(Alu::Or, false, RAX, RDX);
            c.a.alu_imm(Alu::Add, false, RAX, 0x10000);
            c.has_pair(&set, no);
            c.a.alu_imm(Alu::Sub, true, reg, 2);
            c.jmp(done);
        });
    }

    /// Puts the character into `eax` whose halves are in `eax` and, without its
    /// mark, in `edx`.
    pub(super) fn combine(&mut self) {
        self.a.alu_imm(Alu::And, false, RAX, 0x3FF);
        self.a.shift32(4, RAX, 10);
        self.a.alu(Alu::Or, false, RAX, RDX);
        self.a.alu_imm(Alu::Add, false, RAX, 0x10000);
    }

    /// Goes to `no` unless the character above U+FFFF in `eax` is in the set.
    pub(super) fn has_pair(&mut self, set: &Set<'a>, no: Label) {
        match (set.high, set.class) {
            (High::All, _) => {}
            (High::None, _) | (_, None) => self.jmp(no),
            (_, Some(class)) => {
                let class = std::ptr::from_ref(class) as u64;
                self.call_rust(contains as *const () as usize, false, |a| {
                    a.imm(RDI, class);
                    a.mov32(RSI, RAX);
                });
                self.a.alu_imm(Alu::And, false, RAX, 0xFF);
                self.jcc(C::E, no);
            }
        }
    }

    /// Takes the last character of a loop back that ends at `CUR`.
    pub(super) fn shorter(&mut self, wide: bool, back: bool) {
        if !wide {
            self.a
                .alu_imm(if back { Alu::Add } else { Alu::Sub }, true, CUR, 1);
            return;
        }
        // There is one; a pair is given back whole.
        let done = self.label();
        let (near, far, first, second) = if back {
            (0, 1, 0xD800, 0xDC00)
        } else {
            (-1, -2, 0xDC00, 0xD800)
        };
        let m = self.unit(CUR, near);
        self.load_unit(RAX, m);
        let step = if back { 1 } else { -1 };
        self.a.alu_imm(Alu::Add, true, CUR, step);
        self.a.alu_imm(Alu::And, false, RAX, 0xFC00);
        self.a.alu_imm(Alu::Cmp, false, RAX, first);
        self.jcc(C::Ne, done);
        if back {
            self.a.test(true, CUR, CUR);
            self.jcc(C::Ge, done);
        } else {
            self.a.alu(Alu::Cmp, true, CUR, BEGIN);
            self.jcc(C::Le, done);
        }
        let m = self.unit(CUR, far - step);
        self.load_unit(RAX, m);
        self.a.alu_imm(Alu::And, false, RAX, 0xFC00);
        self.a.alu_imm(Alu::Cmp, false, RAX, second);
        self.jcc(C::Ne, done);
        self.a.alu_imm(Alu::Add, true, CUR, step);
        self.bind(done);
    }

    /// Loops over characters that may be pairs, and backwards.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn slow_loop(
        &mut self,
        at: usize,
        wide: bool,
        back: bool,
        kind: LoopKind,
        class: u16,
        filter: u16,
        min: u32,
        max: u32,
    ) -> Option<()> {
        const MAX_UNROLLED: u32 = 4;
        let set = self.class(class);
        let fail = self.fail(at);
        self.settle();
        self.a.mov(CUR, AT);
        let step = move |c: &mut Self, no: Label| {
            if back {
                c.step_back(&set, CUR, wide, no);
            } else {
                c.step(&set, CUR, no);
            }
        };
        if min > MAX_UNROLLED {
            self.a.store32_imm(field(COUNTER), i32::try_from(min).ok()?);
            let again = self.here();
            step(self, fail);
            self.a.dec_mem32(field(COUNTER));
            self.jcc(C::G, again);
        } else {
            for _ in 0..min {
                step(self, fail);
            }
        }
        let after = at as u32 + 1;
        if kind == LoopKind::Lazy {
            let bounded = max != INFINITE;
            let words = 1 + i32::from(bounded);
            if bounded {
                // How many more it can take.
                let left = i32::try_from(max - min).ok()?;
                self.a.store32_imm(Mem::at(SP, 0), left);
            }
            let filter = self.program.filters[usize::from(filter)];
            let more = self.label();
            let again = self.here();
            self.allows(&filter, CUR, 0, back, &Filter::ANY, more);
            let l = self.resume_label(Site::Choice(at as u32));
            self.push_entry(l, CUR, 8 * words - 8);
            self.a.alu_imm(Alu::Add, true, SP, 8 * words);
            self.slack += words as usize;
            self.a.mov(AT, CUR);
            self.later(move |c| {
                c.bind(more);
                if bounded {
                    c.a.dec_mem32(Mem::at(SP, 0));
                    c.jcc(C::L, fail);
                }
                step(c, fail);
                c.jmp(again);
            });
            self.state = State::default();
            self.leave(after, State::default());
            return Some(());
        }
        self.a.store32(Mem::at(SP, 0), CUR);
        let left = max - min;
        if max != INFINITE {
            self.a
                .store32_imm(field(COUNTER), i32::try_from(left).ok()?);
        }
        if max != min {
            let class = &self.program.classes[usize::from(class)];
            if !back && max == INFINITE && class.has_all_high() {
                // Units will do.
                self.run(&set, false, INFINITE);
            } else {
                let out = self.label();
                let again = self.here();
                if max != INFINITE {
                    self.a.dec_mem32(field(COUNTER));
                    self.jcc(C::L, out);
                }
                step(self, out);
                self.jmp(again);
                self.bind(out);
            }
            self.a.dec_mem32(field(offset_of!(Context, fuel)));
        }
        if kind == LoopKind::Greedy {
            let filter = self.program.filters[usize::from(filter)];
            let less = self.label();
            let again = self.here();
            self.allows(&filter, CUR, 0, back, &Filter::ANY, less);
            let l = self.resume_label(Site::Choice(at as u32));
            self.push_entry(l, CUR, 8);
            self.a.alu_imm(Alu::Add, true, SP, 16);
            self.slack += 2;
            self.later(move |c| {
                c.bind(less);
                c.a.cmp32_mem(CUR, Mem::at(SP, 0));
                c.jcc(C::E, fail);
                c.shorter(wide, back);
                c.jmp(again);
            });
        }
        self.a.mov(AT, CUR);
        self.state = State::default();
        self.leave(after, State::default());
        Some(())
    }

    pub(super) fn resume_slow_lazy(
        &mut self,
        at: usize,
        wide: bool,
        back: bool,
        class: u16,
        filter: u16,
        bounded: bool,
    ) {
        let set = self.class(class);
        let filter = self.program.filters[usize::from(filter)];
        let none = self.label();
        self.a.load_i32(CUR, Mem::at(SP, -8));
        self.poll();
        let again = self.here();
        if bounded {
            self.a.dec_mem32(Mem::at(SP, -16));
            self.jcc(C::L, none);
        }
        if back {
            self.step_back(&set, CUR, wide, none);
        } else {
            self.step(&set, CUR, none);
        }
        self.allows(&filter, CUR, 0, back, &Filter::ANY, again);
        self.a.store32(Mem::at(SP, -8), CUR);
        self.a.mov(AT, CUR);
        self.jmp(self.ops[at + 1]);
        self.bind(none);
        self.a
            .alu_imm(Alu::Sub, true, SP, 8 * (1 + i32::from(bounded)));
        let fail = self.fail(at);
        self.jmp(fail);
    }

    // ---- assertions ------------------------------------------------------------------

    /// Goes to `no` unless the unit after the position (before it if `behind`) is
    /// in the set, or is not if `inverse`. The edge of the input counts as
    /// `edge`.
    pub(super) fn beside(
        &mut self,
        set: &Set<'a>,
        inverse: bool,
        behind: bool,
        edge: bool,
        no: Label,
    ) {
        self.settle();
        let known = if behind {
            self.state.before
        } else {
            self.state.next
        };
        let yes = self.label();
        if known.end {
            if behind {
                self.a.alu(Alu::Cmp, true, AT, BEGIN);
                self.jcc(C::Le, if edge { yes } else { no });
            } else {
                self.a.test(true, AT, AT);
                self.jcc(C::Ge, if edge { yes } else { no });
            }
        }
        let m = self.unit(AT, if behind { -1 } else { 0 });
        if inverse {
            self.test(set, m, yes);
            self.jmp(no);
        } else {
            self.test(set, m, no);
        }
        self.bind(yes);
    }

    /// `follow` is what has to come next for a match.
    pub(super) fn assert(&mut self, a: Assertion, follow: &Filter, back: bool, no: Label) {
        match a {
            Assertion::InputStart => {
                self.settle();
                self.a.alu(Alu::Cmp, true, AT, BEGIN);
                self.jcc(C::Ne, no);
            }
            Assertion::InputEnd => {
                if self.state.next.end {
                    self.a.alu_imm(Alu::Cmp, true, AT, -self.state.ahead);
                    self.jcc(C::Ne, no);
                } else {
                    self.jmp(no);
                }
            }
            Assertion::LineStart => self.beside(&newlines(), false, true, true, no),
            Assertion::LineEnd => self.beside(&newlines(), false, false, true, no),
            Assertion::InputEndOrFinalNewline => unreachable!("not compiled"),
            Assertion::WordBoundary { negated, folding } => {
                let word = words(folding);
                let is_word = |f: &Filter| {
                    if word.covers(f) {
                        Some(true)
                    } else if word.excludes(f) {
                        Some(false)
                    } else {
                        None
                    }
                };
                let (mut before, mut next) = (self.state.before, self.state.next);
                // What does not fit there fails anyway.
                if back {
                    before = both(&before, follow);
                } else {
                    next = both(&next, follow);
                }
                match (is_word(&before), is_word(&next)) {
                    (Some(b), Some(n)) => {
                        if (b != n) == negated {
                            self.jmp(no);
                        }
                    }
                    (Some(b), None) => {
                        // `beside` tests for a word character or for none.
                        let want = b == negated;
                        self.beside(&word, !want, false, !want, no);
                    }
                    (None, Some(n)) => {
                        let want = n == negated;
                        self.beside(&word, !want, true, !want, no);
                    }
                    (None, None) => {
                        let (other, done) = (self.label(), self.label());
                        self.beside(&word, false, true, false, other);
                        self.beside(&word, !negated, false, !negated, no);
                        self.jmp(done);
                        self.bind(other);
                        self.beside(&word, negated, false, negated, no);
                        self.bind(done);
                    }
                }
            }
        }
    }
}
