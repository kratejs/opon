//! The matcher: a backtracking interpreter for the bytecode.

use std::marker::PhantomData;

use crate::ast::{Assertion, INFINITE};
use crate::class::{Class, Filter};
use crate::program::{LoopKind, LoopShape, Op, Prefilter, Program, Start, UNSET};
#[cfg(target_arch = "x86_64")]
use crate::simd::Avx2;
use crate::simd::{Kernel, Portable, Unit, find_buckets, find_pair};
use crate::{ExecError, Limits, unicode};

/// Steps between two calls of the interrupt callback.
const FUEL: i32 = 5000;

/// Reusable memory of the matcher.
#[derive(Debug, Default)]
pub struct Scratch {
    stack: Vec<Entry>,
    registers: Vec<u32>,
    pub(crate) native: crate::native::Memory,
}

impl Scratch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes held between matches.
    pub fn memory_size(&self) -> usize {
        self.stack.capacity() * size_of::<Entry>()
            + self.registers.capacity() * 4
            + self.native.size()
    }

    /// Frees memory if an unusual match left more than `bytes` behind.
    pub fn shrink_to(&mut self, bytes: usize) {
        if self.memory_size() > bytes {
            self.stack = Vec::new();
            self.native = Default::default();
        }
    }
}

/// A backtrack stack entry; what it is stands in the top bits of `op`.
#[derive(Clone, Copy, Debug)]
struct Entry {
    op: u32,
    a: u32,
    b: u32,
}

const KIND_SHIFT: u32 = 30;
const INDEX: u32 = (1 << KIND_SHIFT) - 1;
/// Continue at the op, at position `a`.
const CHOICE: u32 = 0;
/// Set the register (instead of an op) to `a`.
const REGISTER: u32 = 1 << KIND_SHIFT;
/// Leave a greedy loop at the best position from `b` back to `a`.
const GREEDY: u32 = 2 << KIND_SHIFT;
/// Continue a lazy loop that was left at `a`, for at most `b` more.
const LAZY: u32 = 3 << KIND_SHIFT;

struct Machine<'a, 'l, U, K> {
    program: &'a Program,
    /// At most `UNSET - 1` units, so positions fit `u32`.
    input: &'a [U],
    registers: &'a mut [u32],
    stack: &'a mut Vec<Entry>,
    max_entries: usize,
    fuel: i32,
    limits: &'a mut Limits<'l>,
    /// The caller has checked that the processor has what `K` needs.
    kernel: PhantomData<K>,
}

/// Runs a search. On success the capture slots are in `scratch.registers`.
pub fn search<U: Unit>(
    program: &Program,
    input: &[U],
    from: usize,
    sticky: bool,
    scratch: &mut Scratch,
    limits: &mut Limits<'_>,
) -> Result<bool, ExecError> {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2,bmi1,bmi2")]
        fn avx2<U: Unit>(
            program: &Program,
            input: &[U],
            from: usize,
            sticky: bool,
            scratch: &mut Scratch,
            limits: &mut Limits<'_>,
        ) -> Result<bool, ExecError> {
            search_with::<U, Avx2>(program, input, from, sticky, scratch, limits)
        }
        if is_x86_feature_detected!("avx2")
            && is_x86_feature_detected!("bmi1")
            && is_x86_feature_detected!("bmi2")
        {
            // SAFETY: the features were just checked.
            return unsafe { avx2(program, input, from, sticky, scratch, limits) };
        }
    }
    search_with::<U, Portable>(program, input, from, sticky, scratch, limits)
}

/// The whole matcher; inlined, so that it is compiled for the instruction set
/// of the caller.
#[inline(always)]
fn search_with<U: Unit, K: Kernel>(
    program: &Program,
    input: &[U],
    from: usize,
    sticky: bool,
    scratch: &mut Scratch,
    limits: &mut Limits<'_>,
) -> Result<bool, ExecError> {
    if input.len() >= UNSET as usize {
        return Err(ExecError::InputTooLong);
    }
    if from > input.len() {
        return Ok(false);
    }
    // Leftovers do no harm: every register is written before it is read,
    // except capture slots, which each attempt resets.
    if scratch.registers.len() != program.register_count {
        scratch.registers.resize(program.register_count, UNSET);
    }
    let max_entries = limits.max_backtrack_bytes / size_of::<Entry>();
    let mut m = Machine {
        program,
        input,
        registers: &mut scratch.registers,
        stack: &mut scratch.stack,
        max_entries,
        fuel: FUEL,
        limits,
        kernel: PhantomData::<K>,
    };
    let from = if m.splits_pair(from) { from - 1 } else { from };
    if program.start == Start::Input && from > 0 {
        return Ok(false);
    }
    m.scan(from, sticky || program.start == Start::Input)
}

/// The text of a scratch after a successful search.
pub fn slots<'s>(program: &Program, scratch: &'s Scratch) -> &'s [u32] {
    &scratch.registers[..program.slot_count]
}

#[inline(always)]
fn is_newline(c: u32) -> bool {
    matches!(c, 0xA | 0xD | 0x2028 | 0x2029)
}

#[inline(always)]
fn is_word(c: u32, folding: bool) -> bool {
    const WORD: [u64; 2] = [0x03FF_0000_0000_0000, 0x07FF_FFFE_87FF_FFFE];
    match c {
        0..=0x7F => WORD[c as usize >> 6] >> (c & 63) & 1 != 0,
        0x17F | 0x212A => folding,
        _ => false,
    }
}

#[inline(always)]
fn is_lead(c: u32) -> bool {
    c & 0xFC00 == 0xD800
}

#[inline(always)]
fn is_trail(c: u32) -> bool {
    c & 0xFC00 == 0xDC00
}

impl<'a, U: Unit, K: Kernel> Machine<'a, '_, U, K> {
    #[inline(always)]
    fn splits_pair(&self, at: usize) -> bool {
        splits_pair(self.program, self.input, at)
    }

    /// Tries every start from `at` on, skipping those that cannot match; with
    /// `once` only `at` itself.
    #[inline(always)]
    fn scan(&mut self, mut at: usize, once: bool) -> Result<bool, ExecError> {
        let entry = if once { 0 } else { self.program.entry };
        let mut required_at = 0;
        loop {
            if !once {
                match self.next_start(at, &mut required_at) {
                    Some(next) => at = next,
                    None => return Ok(false),
                }
            }
            // The only call, since `attempt` is large and always inlined.
            if self.attempt(at, entry)? {
                return Ok(true);
            }
            if once {
                return Ok(false);
            }
            if let Some((class, wide)) = self.program.leading_loop {
                at = self.leading_run_end(class, wide, at);
            }
            // Inside a pair now, perhaps; `next_start` handles that.
            at += 1;
            if at > self.input.len() {
                return Ok(false);
            }
        }
    }

    /// The first candidate from `at` on that is a valid position and has the
    /// required unit after it; `required_at` remembers one behind that unit.
    #[inline(always)]
    fn next_start(&self, mut at: usize, required_at: &mut usize) -> Option<usize> {
        loop {
            at = self.candidate(at)?;
            if !self.splits_pair(at) {
                break;
            }
            at += 1;
        }
        if let Some(probe) = self.program.required
            && *required_at <= at
        {
            if !U::UTF16 && probe.value > 0xFF {
                return None;
            }
            let found = find_pair(probe, probe, self.input, at);
            if found == self.input.len() {
                return None;
            }
            *required_at = found + 1;
        }
        Some(at)
    }

    /// The end of the run that the leading loop of the program takes at `at`.
    #[inline(always)]
    fn leading_run_end(&mut self, class: u16, wide: bool, at: usize) -> usize {
        let class = &self.program.classes[usize::from(class)];
        if !(wide && U::UTF16) {
            return self.scan_run(class, at);
        }
        let mut end = at;
        while let Some((c, next)) = self.step::<false, true>(end)
            && class.contains(c)
        {
            end = next;
        }
        end
    }

    /// The first position from `at` on where a match may start.
    #[inline(always)]
    fn candidate(&self, mut at: usize) -> Option<usize> {
        let program = self.program;
        let s = self.input;
        let shift = program.prefilter_shift;
        match &program.prefilter {
            Prefilter::Pair(a, b) => {
                if !U::UTF16 && (a.value > 0xFF || b.value > 0xFF) {
                    return None;
                }
                let found = find_pair(*a, *b, s, at.saturating_sub(shift));
                return (found < s.len()).then_some(found + shift);
            }
            Prefilter::Buckets(b) => {
                let from = at.saturating_sub(shift);
                if b.accepts(s, from) {
                    return Some(from + shift);
                }
                let found = find_buckets(b, s, from);
                return (found < s.len()).then_some(found + shift);
            }
            Prefilter::None => {}
        }
        match (program.start, &program.start_classes[..]) {
            (Start::Word, [word, other]) => {
                // Skip the rest of a word, then what is not one.
                if at > 0 && is_word(s[at - 1].code(), false) {
                    at = self.scan_run(word, at);
                }
                loop {
                    at = self.scan_run(other, at);
                    if program.first.allows(s.get(at)?.code()) {
                        return Some(at);
                    }
                    at = self.scan_run(word, at);
                }
            }
            (Start::Line, [line]) => loop {
                if at > 0 && !is_newline(s[at - 1].code()) {
                    at = self.scan_run(line, at) + 1;
                }
                match s.get(at) {
                    Some(u) if program.first.allows(u.code()) => return Some(at),
                    Some(_) => at += 1,
                    None => return (at == s.len() && program.first.end).then_some(at),
                }
            },
            _ => match s[at..].iter().position(|u| program.first.allows(u.code())) {
                Some(n) => Some(at + n),
                None => program.first.end.then_some(s.len()),
            },
        }
    }

    /// The end of the run of `class` from `at`.
    #[inline(always)]
    fn scan_run(&self, class: &Class, at: usize) -> usize {
        debug_assert!(at <= self.input.len());
        // SAFETY: `search` picked `K` for this processor, and callers keep
        // `at` within the input.
        unsafe { K::run_end(class, self.input, at, self.input.len()) }
    }

    /// Whether the filter accepts what is ahead of (or with `BACK` before) `at`.
    #[inline(always)]
    fn allows<const BACK: bool>(&self, filter: &Filter, at: usize) -> bool {
        let i = if BACK { at.wrapping_sub(1) } else { at };
        match self.input.get(i) {
            Some(u) => filter.allows(u.code()),
            None => filter.end,
        }
    }

    /// The next character in matching direction and the position behind it.
    #[inline(always)]
    fn step<const BACK: bool, const WIDE: bool>(&self, at: usize) -> Option<(u32, usize)> {
        let s = self.input;
        if BACK {
            let i = at.checked_sub(1)?;
            let c = s[i].code();
            if WIDE && U::UTF16 && is_trail(c) && i > 0 && is_lead(s[i - 1].code()) {
                return Some((pair(s[i - 1].code(), c), i - 1));
            }
            return Some((c, i));
        }
        let c = s.get(at)?.code();
        if WIDE
            && U::UTF16
            && is_lead(c)
            && let Some(low) = s.get(at + 1)
            && is_trail(low.code())
        {
            return Some((pair(c, low.code()), at + 2));
        }
        Some((c, at + 1))
    }

    /// End of the run of `class` from `at`, at most `limit`.
    #[inline(always)]
    fn run_end(&mut self, class: &Class, at: usize, limit: usize) -> usize {
        let limit = limit.min(self.input.len());
        debug_assert!(at <= limit);
        // SAFETY: `search` picked `K` for this processor, and positions never
        // exceed the length of the input.
        let end = unsafe { K::run_end(class, self.input, at, limit) };
        self.fuel -= ((end - at) >> 6) as i32;
        end
    }

    #[inline(always)]
    fn push(&mut self, op: u32, a: usize, b: usize) -> Result<(), ExecError> {
        if self.stack.len() == self.stack.capacity() {
            self.grow()?;
        }
        self.stack.push(Entry {
            op,
            a: a as u32,
            b: b as u32,
        });
        Ok(())
    }

    #[cold]
    fn grow(&mut self) -> Result<(), ExecError> {
        let room = self.max_entries.saturating_sub(self.stack.len());
        if room == 0 {
            return Err(ExecError::BacktrackLimit);
        }
        self.stack.reserve_exact(self.stack.len().max(64).min(room));
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn poll(&mut self) -> Result<(), ExecError> {
        self.fuel = FUEL;
        if let Some(interrupt) = &mut self.limits.interrupt
            && interrupt().is_break()
        {
            return Err(ExecError::Interrupted);
        }
        Ok(())
    }

    /// Writes a register so that backtracking restores it. With an empty
    /// stack failure ends the attempt, which makes old values worthless.
    #[inline(always)]
    fn set(&mut self, register: u32, value: usize) -> Result<(), ExecError> {
        let old = self.registers[register as usize];
        if !self.stack.is_empty() {
            self.push(REGISTER | register, old as usize, 0)?;
        }
        self.registers[register as usize] = value as u32;
        Ok(())
    }

    /// Matches at `start` only.
    #[inline(always)]
    fn attempt(&mut self, start: usize, entry: usize) -> Result<bool, ExecError> {
        let program = self.program;
        let s = self.input;
        self.stack.clear();
        if program.slot_count > 2 {
            self.registers[2..program.slot_count].fill(UNSET);
        }
        self.registers[0] = start as u32;
        let ops = &program.ops[..];
        let mut pc = entry;
        let mut at = start;
        'run: loop {
            // An arm that succeeds continues; one that fails falls out of the
            // match, to the backtracking below.
            debug_assert!(pc < ops.len() && at <= s.len());
            // SAFETY: `emit` ends every program with `Match` and creates only
            // jump targets inside it, so `pc` stays in bounds.
            match *unsafe { ops.get_unchecked(pc) } {
                Op::Match => {
                    self.registers[1] = at as u32;
                    return Ok(true);
                }
                Op::Fail => {}
                Op::Unit { value, mask } => {
                    if let Some(u) = s.get(at)
                        && u.code() | u32::from(mask) == u32::from(value)
                    {
                        at += 1;
                        pc += 1;
                        continue;
                    }
                }
                Op::Literal { at: from, len } => {
                    let (from, len) = (from as usize, len as usize);
                    if let Some(text) = s.get(at..at + len)
                        && text
                            .iter()
                            .zip(&program.bytes[from..from + len])
                            .all(|(a, b)| a.code() == u32::from(*b))
                    {
                        at += len;
                        pc += 1;
                        continue;
                    }
                }
                Op::LiteralUtf16 { at: from, len } => {
                    let (from, len) = (from as usize, len as usize);
                    if U::UTF16
                        && let Some(text) = s.get(at..at + len)
                        && text
                            .iter()
                            .zip(&program.units[from..from + len])
                            .all(|(a, b)| a.code() == u32::from(*b))
                    {
                        at += len;
                        pc += 1;
                        continue;
                    }
                }
                Op::LiteralMasked {
                    at: from,
                    len,
                    back,
                } => {
                    let (from, len) = (from as usize, len as usize);
                    let begin = if back { at.checked_sub(len) } else { Some(at) };
                    if let Some(begin) = begin
                        && let Some(text) = s.get(begin..begin + len)
                        && text
                            .iter()
                            .zip(program.units[from..from + 2 * len].as_chunks::<2>().0)
                            .all(|(u, &[value, mask])| {
                                u.code() | u32::from(mask) == u32::from(value)
                            })
                    {
                        at = if back { begin } else { at + len };
                        pc += 1;
                        continue;
                    }
                }
                Op::Set { class } => {
                    if let Some(u) = s.get(at)
                        && self.class(class).contains(u.code())
                    {
                        at += 1;
                        pc += 1;
                        continue;
                    }
                }
                Op::SetRun { class, count } => {
                    let class = self.class(class);
                    let count = count as usize;
                    if count <= s.len() - at
                        && s[at..at + count].iter().all(|u| class.contains(u.code()))
                    {
                        at += count;
                        pc += 1;
                        continue;
                    }
                }
                Op::SetAny { class, wide, back } => {
                    let next = match (back, wide) {
                        (false, false) => self.step::<false, false>(at),
                        (false, true) => self.step::<false, true>(at),
                        (true, false) => self.step::<true, false>(at),
                        (true, true) => self.step::<true, true>(at),
                    };
                    if let Some((c, next)) = next
                        && self.class(class).contains(c)
                    {
                        at = next;
                        pc += 1;
                        continue;
                    }
                }
                Op::LoopPossessive { class, min, max } => {
                    let end = self.run_end(self.class(class), at, limit(at, max, s.len()));
                    if end - at >= min as usize {
                        at = end;
                        pc += 1;
                        continue;
                    }
                }
                Op::LoopGreedy {
                    class,
                    filter,
                    min,
                    max,
                } => {
                    let end = self.run_end(self.class(class), at, limit(at, max, s.len()));
                    if end - at >= min as usize
                        && let Some(exit) =
                            self.greedy_exit::<false, false>(pc, filter, at + min as usize, end)?
                    {
                        at = exit;
                        pc += 1;
                        continue;
                    }
                }
                Op::LoopLazy {
                    class,
                    filter,
                    min,
                    max,
                } => {
                    let needed = min as usize;
                    if needed <= s.len() - at {
                        let begin = at + needed;
                        let c = self.class(class);
                        if s[at..begin].iter().all(|u| c.contains(u.code()))
                            && let Some(exit) = self.lazy_exit::<false, false>(
                                pc,
                                class,
                                filter,
                                begin,
                                rest(min, max),
                            )?
                        {
                            at = exit;
                            pc += 1;
                            continue;
                        }
                    }
                }
                Op::Loop {
                    shape,
                    class,
                    filter,
                    min,
                    max,
                } => {
                    if let Some(exit) = self.any_loop(pc, shape, class, filter, min, max, at)? {
                        at = exit;
                        pc += 1;
                        continue;
                    }
                }
                Op::Jump { to } => {
                    pc = to as usize;
                    continue;
                }
                Op::Split { first, second } => {
                    self.push(CHOICE | second, at, 0)?;
                    pc = first as usize;
                    continue;
                }
                Op::Choose {
                    first,
                    second,
                    filter,
                    back,
                } => {
                    let (a, b) = {
                        let filter = usize::from(filter);
                        let f = &program.filters[filter..filter + 2];
                        if back {
                            (
                                self.allows::<true>(&f[0], at),
                                self.allows::<true>(&f[1], at),
                            )
                        } else {
                            (
                                self.allows::<false>(&f[0], at),
                                self.allows::<false>(&f[1], at),
                            )
                        }
                    };
                    if a {
                        if b {
                            self.push(CHOICE | second, at, 0)?;
                        }
                        pc = first as usize;
                        continue;
                    }
                    if b {
                        pc = second as usize;
                        continue;
                    }
                }
                Op::Save { register } => {
                    self.set(register, at)?;
                    pc += 1;
                    continue;
                }
                Op::Clear { from, to } => {
                    for register in from..to {
                        if self.registers[register as usize] != UNSET {
                            self.set(register, UNSET as usize)?;
                        }
                    }
                    pc += 1;
                    continue;
                }
                Op::Progress { register } => {
                    if self.registers[register as usize] != at as u32 {
                        pc += 1;
                        continue;
                    }
                }
                Op::CounterInit { counter } => {
                    self.set(program.counters[usize::from(counter)].register, 0)?;
                    pc += 1;
                    continue;
                }
                Op::CounterLoop { counter } => {
                    let c = &program.counters[usize::from(counter)];
                    let count = self.registers[c.register as usize];
                    let (first, second) = if c.greedy {
                        (c.body, c.exit)
                    } else {
                        (c.exit, c.body)
                    };
                    pc = if count < c.min {
                        c.body
                    } else if count >= c.max {
                        c.exit
                    } else {
                        self.push(CHOICE | second, at, 0)?;
                        first
                    } as usize;
                    continue;
                }
                Op::CounterEnter { counter } => {
                    // An iteration may consume nothing, so failures alone do
                    // not bound the time between polls.
                    self.fuel -= 1;
                    if self.fuel <= 0 {
                        self.poll()?;
                    }
                    let c = &program.counters[usize::from(counter)];
                    let count = self.registers[c.register as usize];
                    self.set(c.register, count.saturating_add(1) as usize)?;
                    if c.position != UNSET {
                        self.set(c.position, at)?;
                    }
                    pc += 1;
                    continue;
                }
                Op::CounterProgress { counter } => {
                    let c = &program.counters[usize::from(counter)];
                    let moved = self.registers[c.position as usize] != at as u32;
                    if moved || self.registers[c.register as usize] <= c.min {
                        pc += 1;
                        continue;
                    }
                }
                Op::Look { register, .. } => {
                    self.registers[register as usize] = self.stack.len() as u32;
                    self.registers[register as usize + 1] = at as u32;
                    pc += 1;
                    continue;
                }
                Op::LookEnd { register, captures } => {
                    let height = self.registers[register as usize] as usize;
                    at = self.registers[register as usize + 1] as usize;
                    if captures {
                        let mut kept = height;
                        for i in height..self.stack.len() {
                            let entry = self.stack[i];
                            if entry.op & !INDEX == REGISTER {
                                self.stack[kept] = entry;
                                kept += 1;
                            }
                        }
                        self.stack.truncate(kept);
                    } else {
                        self.stack.truncate(height);
                    }
                    pc += 1;
                    continue;
                }
                Op::LookNot {
                    register, after, ..
                } => {
                    self.registers[register as usize] = self.stack.len() as u32;
                    self.push(CHOICE | after, at, 0)?;
                    pc += 1;
                    continue;
                }
                Op::LookNotEnd { register } => {
                    let height = self.registers[register as usize] as usize;
                    while self.stack.len() > height {
                        if let Some(e) = self.stack.pop()
                            && e.op & !INDEX == REGISTER
                        {
                            self.registers[(e.op & INDEX) as usize] = e.a;
                        }
                    }
                }
                Op::BackReference { .. } => {
                    if let Some(end) = back_reference(program, s, self.registers, pc, at) {
                        at = end;
                        pc += 1;
                        continue;
                    }
                }
                Op::Assert(assertion) => {
                    if self.holds(assertion, at) {
                        pc += 1;
                        continue;
                    }
                }
            }

            self.fuel -= 1;
            if self.fuel <= 0 {
                self.poll()?;
            }
            loop {
                let Some(e) = self.stack.pop() else {
                    return Ok(false);
                };
                let index = (e.op & INDEX) as usize;
                match e.op & !INDEX {
                    CHOICE => {
                        pc = index;
                        at = e.a as usize;
                        continue 'run;
                    }
                    REGISTER => self.registers[index] = e.a,
                    kind => {
                        if let Some(exit) = self.resume_loop(kind, index, e.a as usize, e.b)? {
                            pc = index + 1;
                            at = exit;
                            continue 'run;
                        }
                    }
                }
            }
        }
    }

    #[inline(always)]
    fn class(&self, id: u16) -> &'a Class {
        &self.program.classes[usize::from(id)]
    }

    /// Takes the next exit of a loop from its stack entry.
    #[inline]
    fn resume_loop(
        &mut self,
        kind: u32,
        pc: usize,
        a: usize,
        b: u32,
    ) -> Result<Option<usize>, ExecError> {
        match self.program.ops[pc] {
            Op::LoopGreedy { filter, .. } => {
                self.greedy_exit::<false, false>(pc, filter, a, b as usize)
            }
            Op::LoopLazy { class, filter, .. } => {
                self.lazy_more::<false, false>(pc, class, filter, a, b)
            }
            Op::Loop {
                shape,
                class,
                filter,
                ..
            } => {
                let greedy = kind == GREEDY;
                let b_at = b as usize;
                match (greedy, shape.back, shape.wide) {
                    (true, false, false) => self.greedy_exit::<false, false>(pc, filter, a, b_at),
                    (true, false, true) => self.greedy_exit::<false, true>(pc, filter, a, b_at),
                    (true, true, false) => self.greedy_exit::<true, false>(pc, filter, a, b_at),
                    (true, true, true) => self.greedy_exit::<true, true>(pc, filter, a, b_at),
                    (false, false, false) => {
                        self.lazy_more::<false, false>(pc, class, filter, a, b)
                    }
                    (false, false, true) => self.lazy_more::<false, true>(pc, class, filter, a, b),
                    (false, true, false) => self.lazy_more::<true, false>(pc, class, filter, a, b),
                    (false, true, true) => self.lazy_more::<true, true>(pc, class, filter, a, b),
                }
            }
            _ => Ok(None),
        }
    }

    /// Picks the exit of a greedy loop farthest along, from `end` back to
    /// `begin`, where the filter allows it; records the exits that remain.
    #[inline(always)]
    fn greedy_exit<const BACK: bool, const WIDE: bool>(
        &mut self,
        pc: usize,
        filter: u16,
        begin: usize,
        end: usize,
    ) -> Result<Option<usize>, ExecError> {
        let program = self.program;
        let filter = &program.filters[usize::from(filter)];
        let mut exit = end;
        while !self.allows::<BACK>(filter, exit) {
            if exit == begin {
                return Ok(None);
            }
            exit = self.shorter::<BACK, WIDE>(exit);
        }
        if exit != begin {
            let next = self.shorter::<BACK, WIDE>(exit);
            self.push(GREEDY | pc as u32, begin, next)?;
        }
        Ok(Some(exit))
    }

    /// Gives back the last character of a loop that ends at `exit`.
    #[inline(always)]
    fn shorter<const BACK: bool, const WIDE: bool>(&self, exit: usize) -> usize {
        let next = if BACK {
            self.step::<false, WIDE>(exit).map(|n| n.1)
        } else {
            self.step::<true, WIDE>(exit).map(|n| n.1)
        };
        // There is one: the loop consumed something.
        next.unwrap_or(exit)
    }

    /// Picks the nearest exit of a lazy loop at or after `exit`, with at most
    /// `more` further iterations; records how to continue.
    #[inline(always)]
    fn lazy_exit<const BACK: bool, const WIDE: bool>(
        &mut self,
        pc: usize,
        class: u16,
        filter: u16,
        mut exit: usize,
        mut more: u32,
    ) -> Result<Option<usize>, ExecError> {
        let program = self.program;
        let filter = &program.filters[usize::from(filter)];
        let class = &program.classes[usize::from(class)];
        while !self.allows::<BACK>(filter, exit) {
            match self.step::<BACK, WIDE>(exit) {
                Some((c, next)) if more > 0 && class.contains(c) => exit = next,
                _ => return Ok(None),
            }
            more = less(more);
        }
        if more > 0 {
            self.push(LAZY | pc as u32, exit, more as usize)?;
        }
        Ok(Some(exit))
    }

    /// Extends a lazy loop that was left at `exit`.
    #[inline(always)]
    fn lazy_more<const BACK: bool, const WIDE: bool>(
        &mut self,
        pc: usize,
        class: u16,
        filter: u16,
        exit: usize,
        more: u32,
    ) -> Result<Option<usize>, ExecError> {
        match self.step::<BACK, WIDE>(exit) {
            Some((c, next)) if self.class(class).contains(c) => {
                self.lazy_exit::<BACK, WIDE>(pc, class, filter, next, less(more))
            }
            _ => Ok(None),
        }
    }

    /// `Op::Loop`: wide classes and backward loops.
    #[expect(clippy::too_many_arguments)]
    #[inline(always)]
    fn any_loop(
        &mut self,
        pc: usize,
        shape: LoopShape,
        class: u16,
        filter: u16,
        min: u32,
        max: u32,
        at: usize,
    ) -> Result<Option<usize>, ExecError> {
        match (shape.back, shape.wide && U::UTF16) {
            (false, false) => {
                self.general_loop::<false, false>(pc, shape.kind, class, filter, min, max, at)
            }
            (false, true) => {
                self.general_loop::<false, true>(pc, shape.kind, class, filter, min, max, at)
            }
            (true, false) => {
                self.general_loop::<true, false>(pc, shape.kind, class, filter, min, max, at)
            }
            (true, true) => {
                self.general_loop::<true, true>(pc, shape.kind, class, filter, min, max, at)
            }
        }
    }

    #[expect(clippy::too_many_arguments)]
    #[inline(always)]
    fn general_loop<const BACK: bool, const WIDE: bool>(
        &mut self,
        pc: usize,
        kind: LoopKind,
        class_id: u16,
        filter: u16,
        min: u32,
        max: u32,
        at: usize,
    ) -> Result<Option<usize>, ExecError> {
        let class = self.class(class_id);
        let mut begin = at;
        for _ in 0..min {
            match self.step::<BACK, WIDE>(begin) {
                Some((c, next)) if class.contains(c) => begin = next,
                _ => return Ok(None),
            }
        }
        let mut more = rest(min, max);
        if kind == LoopKind::Lazy {
            return self.lazy_exit::<BACK, WIDE>(pc, class_id, filter, begin, more);
        }
        let mut end = begin;
        // Units will do for code points if the class has all of either half.
        if !BACK && more == INFINITE && (!WIDE || class.has_all_high()) {
            end = self.run_end(class, begin, self.input.len());
        } else {
            while more > 0
                && let Some((c, next)) = self.step::<BACK, WIDE>(end)
                && class.contains(c)
            {
                end = next;
                more = less(more);
            }
            self.fuel -= (end.abs_diff(begin) >> 4) as i32;
        }
        if kind == LoopKind::Possessive {
            return Ok(Some(end));
        }
        self.greedy_exit::<BACK, WIDE>(pc, filter, begin, end)
    }

    #[inline]
    fn holds(&self, assertion: Assertion, at: usize) -> bool {
        let s = self.input;
        match assertion {
            Assertion::InputStart => at == 0,
            Assertion::InputEnd => at == s.len(),
            Assertion::LineStart => at == 0 || is_newline(s[at - 1].code()),
            Assertion::LineEnd => at == s.len() || is_newline(s[at].code()),
            Assertion::InputEndOrFinalNewline => match &s[at..] {
                [] => true,
                [a] => is_newline(a.code()),
                [a, b] => a.code() == 0xD && b.code() == 0xA,
                _ => false,
            },
            Assertion::WordBoundary { negated, folding } => {
                let before = at > 0 && is_word(s[at - 1].code(), folding);
                let after = at < s.len() && is_word(s[at].code(), folding);
                (before != after) != negated
            }
        }
    }
}

/// Whether `at` lies inside a surrogate pair that matching must not split.
#[inline(always)]
fn splits_pair<U: Unit>(program: &Program, s: &[U], at: usize) -> bool {
    U::UTF16
        && program.unicode
        && at > 0
        && at < s.len()
        && is_trail(s[at].code())
        && is_lead(s[at - 1].code())
}

/// Where matching continues after the back reference `op` at `at`, if it
/// matches.
pub(crate) fn back_reference<U: Unit>(
    program: &Program,
    s: &[U],
    registers: &[u32],
    op: usize,
    at: usize,
) -> Option<usize> {
    let Op::BackReference {
        target,
        ignore_case,
        back,
    } = program.ops[op]
    else {
        return None;
    };
    // Of the groups with one name at most one takes part. A group whose
    // end is not set yet contains the reference and counts as unset.
    let text = program.references[usize::from(target)]
        .iter()
        .find_map(|&group| {
            let slots = &registers[2 * group as usize..][..2];
            (slots[0] != UNSET && slots[1] != UNSET)
                .then(|| &s[slots[0] as usize..slots[1] as usize])
        });
    let Some(text) = text else { return Some(at) };
    let begin = if back {
        at.checked_sub(text.len())?
    } else {
        at
    };
    let other = s.get(begin..begin + text.len())?;
    let end = if back { begin } else { begin + text.len() };
    if splits_pair(program, s, end) {
        return None;
    }
    let same = if !ignore_case {
        text.iter().zip(other).all(|(a, b)| a.code() == b.code())
    } else if program.unicode {
        // Folding never changes the length in units.
        let decode = |s: &[U], i: usize| {
            let c = s[i].code();
            match s.get(i + 1) {
                Some(low) if U::UTF16 && is_lead(c) && is_trail(low.code()) => {
                    (pair(c, low.code()), 2)
                }
                _ => (c, 1),
            }
        };
        let mut i = 0;
        loop {
            if i >= text.len() {
                break true;
            }
            let ((a, len), (b, other_len)) = (decode(text, i), decode(other, i));
            if a != b && (len != other_len || unicode::fold_simple(a) != unicode::fold_simple(b)) {
                break false;
            }
            i += len;
        }
    } else {
        let canonicalize = |u: &U| unicode::canonicalize_unit(u.code() as u16);
        text.iter()
            .zip(other)
            .all(|(a, b)| a.code() == b.code() || canonicalize(a) == canonicalize(b))
    };
    same.then_some(end)
}

#[inline(always)]
fn pair(lead: u32, trail: u32) -> u32 {
    0x10000 + ((lead & 0x3FF) << 10 | trail & 0x3FF)
}

/// The end of the input or `max` units from `at`, whichever is nearer.
#[inline(always)]
fn limit(at: usize, max: u32, len: usize) -> usize {
    if max as usize >= len - at {
        len
    } else {
        at + max as usize
    }
}

/// Iterations left after the mandatory ones.
#[inline(always)]
fn rest(min: u32, max: u32) -> u32 {
    if max == INFINITE { INFINITE } else { max - min }
}

#[inline(always)]
fn less(more: u32) -> u32 {
    if more == INFINITE {
        INFINITE
    } else {
        more.saturating_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The portable kernel must agree with the one for this processor.
    #[test]
    fn kernels_agree() {
        const PATTERNS: &[(&str, &str)] = &[
            (r"\b\w+\b", ""),
            (r"\b(\w+) \1\b", ""),
            (r"(\w+)\s(\w+)", "i"),
            (r"^.*b.*$", "m"),
            (r"[^ ]{3,17}a", ""),
            (r"\w{0,20}é", "u"),
            (r"[^b]+?b", "u"),
            (r"(?:a|bc)*c", ""),
            (r"(?<=\w+ )é+", ""),
            (r"a+b|b+a", ""),
            (r"\p{L}{2,}$", "u"),
        ];
        let mut seed = 3u32;
        for round in 0..400 {
            let len = round % 97;
            let text: Vec<u16> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let pick = [0x61, 0x61, 0x61, 0x62, 0x63, 0x20, 0xE9, 0xA, 0x4E2D];
                    // Every other round fits Latin-1.
                    pick[(seed >> 16) as usize % (pick.len() - round % 2)]
                })
                .collect();
            for &(pattern, flags) in PATTERNS {
                let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
                let flags = crate::Flags::parse(&units(flags)).unwrap();
                let tree = crate::parser::parse(&units(pattern), flags).unwrap();
                let program = crate::emit::emit(&tree, flags.full_unicode()).unwrap();
                compare(&program, &text);
                if round % 2 == 1 {
                    let narrow: Vec<u8> = text.iter().map(|&u| u as u8).collect();
                    compare(&program, &narrow);
                }
            }
        }
    }

    fn compare<U: Unit>(program: &Program, text: &[U]) {
        for from in [0, text.len() / 2, text.len()] {
            let (mut a, mut b) = (Scratch::new(), Scratch::new());
            let mut limits = Limits::default();
            let best = search(program, text, from, false, &mut a, &mut limits).unwrap();
            let plain = search_with::<U, Portable>(program, text, from, false, &mut b, &mut limits);
            assert_eq!(plain, Ok(best));
            if best {
                assert_eq!(slots(program, &a), slots(program, &b));
            }
        }
    }
}
