//! What is known about a program before any code is made for it: which old
//! register values failure has to bring back, and where it goes on.
//!
//! The interpreter notes the old value at every write as long as anything is on
//! the backtrack stack. Here that is only done for a register which one of the
//! alternatives on the stack can read before it writes it.
//!
//! What pushes something is a *site*. Where the topmost entry always comes from
//! the same site, failure can jump there.

use super::set::{Set, both, except, is_empty};
use opon_regexp::native::{Filter, LoopKind, Op, Program};

/// A set of registers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registers(Vec<u64>);

impl Registers {
    fn new(count: usize) -> Registers {
        Registers(vec![0; count.div_ceil(64)])
    }
    fn add(&mut self, r: u32) {
        self.0[r as usize / 64] |= 1 << (r % 64);
    }
    fn remove(&mut self, r: u32) {
        self.0[r as usize / 64] &= !(1 << (r % 64));
    }
    pub fn has(&self, r: u32) -> bool {
        self.0[r as usize / 64] >> (r % 64) & 1 != 0
    }
    /// Adds others and tells whether any was new.
    fn join(&mut self, other: &Registers) -> bool {
        let mut new = false;
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            new |= b & !*a != 0;
            *a |= b;
        }
        new
    }
}

/// What pushes an entry: old register values or an alternative of the op.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Site {
    Undo(u32),
    Choice(u32),
}

/// The topmost entry of the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Top {
    /// The op is never reached.
    Unseen,
    Empty,
    Is(Site),
    Varies,
}

/// Whether an op pushes an alternative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Push {
    Never,
    Always,
    Maybe,
}

pub struct Flow {
    /// Registers that may be read after this op begins and before they are
    /// written.
    pub live: Vec<Registers>,
    /// The registers whose old values each op has to push.
    pub undo: Vec<Vec<u32>>,
    pub push: Vec<Push>,
    pub top: Vec<Top>,
    /// Whether an op is reached in another way than from the one before it.
    pub label: Vec<bool>,
    /// How many ops lead to each.
    pub from: Vec<u32>,
    /// For each `LookEnd` and `LookNotEnd`, the op that begins the lookaround.
    pub look: Vec<u32>,
    /// Whether anything is pushed inside the lookaround that begins here.
    pub look_pushes: Vec<bool>,
    /// Whether ops are inside a lookbehind.
    pub back: Vec<bool>,
}

/// The filter of what follows op `at`, if the rest cannot fail once that filter
/// has accepted the next unit.
fn is_sure(program: &Program, at: usize, filter: &Filter) -> bool {
    let mut at = at;
    let mut consumed = false;
    loop {
        match program.ops[at] {
            Op::Match => return true,
            Op::Save { .. } => {}
            Op::Unit { .. } if !consumed && !filter.high => consumed = true,
            Op::Set { class }
                if !consumed && Set::of_class(&program.classes[usize::from(class)]).is(filter) =>
            {
                consumed = true;
            }
            _ => return false,
        }
        at += 1;
    }
}

fn pushes(program: &Program, at: usize) -> Push {
    let loop_push = |filter: u16| {
        if is_sure(program, at + 1, &program.filters[usize::from(filter)]) {
            Push::Never
        } else {
            Push::Always
        }
    };
    match program.ops[at] {
        Op::Split { .. } | Op::LookNot { .. } => Push::Always,
        Op::CounterLoop { .. } => Push::Maybe,
        Op::LoopGreedy { filter, .. } | Op::LoopLazy { filter, .. } => loop_push(filter),
        Op::Loop { shape, filter, .. } => match shape.kind {
            LoopKind::Possessive => Push::Never,
            // The rest runs in the other direction there.
            _ if shape.back || shape.wide => Push::Always,
            _ => loop_push(filter),
        },
        Op::Choose { first, filter, .. } => {
            let filter = usize::from(filter);
            let (a, b) = (&program.filters[filter], &program.filters[filter + 1]);
            if is_empty(&both(a, b)) {
                Push::Never
            } else if is_empty(&except(a, b)) || first as usize > at {
                Push::Always
            } else {
                Push::Maybe
            }
        }
        _ => Push::Never,
    }
}

/// The registers an op writes.
fn writes(program: &Program, op: Op) -> Vec<u32> {
    match op {
        Op::Save { register } => vec![register],
        Op::Clear { from, to } => (from..to).collect(),
        Op::CounterInit { counter } => vec![program.counters[usize::from(counter)].register],
        Op::CounterEnter { counter } => {
            let c = &program.counters[usize::from(counter)];
            let mut all = vec![c.register];
            if c.position != opon_regexp::UNSET {
                all.push(c.position);
            }
            all
        }
        _ => Vec::new(),
    }
}

/// The ops that can run after this one.
fn next(program: &Program, at: usize) -> Vec<u32> {
    let after = at as u32 + 1;
    match program.ops[at] {
        Op::Match | Op::Fail | Op::LookNotEnd { .. } => Vec::new(),
        Op::Jump { to } => vec![to],
        Op::Split { first, second } | Op::Choose { first, second, .. } => vec![first, second],
        Op::CounterLoop { counter } => {
            let c = &program.counters[usize::from(counter)];
            vec![c.body, c.exit]
        }
        Op::LookNot { after: exit, .. } => vec![after, exit],
        _ => vec![after],
    }
}

/// Live registers, by going over the program backwards until nothing changes.
fn liveness(program: &Program) -> Vec<Registers> {
    let count = program.ops.len();
    let mut live = vec![Registers::new(program.register_count); count];
    loop {
        let mut changed = false;
        for at in (0..count).rev() {
            let mut now = Registers::new(program.register_count);
            for n in next(program, at) {
                now.join(&live[n as usize]);
            }
            let op = program.ops[at];
            for r in writes(program, op) {
                now.remove(r);
            }
            match op {
                Op::Match => (2..program.slot_count as u32).for_each(|r| now.add(r)),
                Op::Progress { register } | Op::LookNotEnd { register } => now.add(register),
                Op::LookEnd { register, .. } => {
                    now.add(register);
                    now.add(register + 1);
                }
                Op::Look { register, .. } => {
                    now.remove(register);
                    now.remove(register + 1);
                }
                Op::LookNot { register, .. } => now.remove(register),
                Op::CounterLoop { counter }
                | Op::CounterEnter { counter }
                | Op::CounterProgress { counter } => {
                    let c = &program.counters[usize::from(counter)];
                    now.add(c.register);
                    if matches!(op, Op::CounterProgress { .. }) {
                        now.add(c.position);
                    }
                }
                Op::BackReference { target, .. } => {
                    for &group in &program.references[usize::from(target)] {
                        now.add(2 * group);
                        now.add(2 * group + 1);
                    }
                }
                _ => {}
            }
            changed |= live[at].join(&now);
        }
        if !changed {
            return live;
        }
    }
}

impl Flow {
    pub fn new(program: &Program) -> Flow {
        let count = program.ops.len();
        let live = liveness(program);
        let push: Vec<Push> = (0..count).map(|at| pushes(program, at)).collect();

        // Lookarounds are properly nested.
        let mut look = vec![0; count];
        let mut look_pushes = vec![false; count];
        let mut back = Vec::with_capacity(count);
        let mut open: Vec<usize> = Vec::new();
        for (at, begin) in look.iter_mut().enumerate() {
            let behind = open.last().is_some_and(|&l| {
                matches!(
                    program.ops[l],
                    Op::Look { behind: true, .. } | Op::LookNot { behind: true, .. }
                )
            });
            back.push(behind);
            match program.ops[at] {
                Op::Look { .. } | Op::LookNot { .. } => open.push(at),
                Op::LookEnd { .. } | Op::LookNotEnd { .. } => {
                    *begin = open.pop().map_or(0, |l| l as u32);
                }
                _ => {}
            }
        }

        // Which registers have a value that an entry of the stack relies on.
        // A lookaround pushes the old values of all it writes at its start, so
        // that only its own alternatives matter inside.
        let mut need = vec![Registers::new(program.register_count); count];
        let end_of = |at: usize| match program.ops[at] {
            Op::Look { after, .. } | Op::LookNot { after, .. } => after as usize,
            _ => at,
        };
        let mut work = vec![0u32];
        let mut seen = vec![false; count];
        let mut flows: Vec<(u32, Registers)> = Vec::new();
        while let Some(at) = work.pop() {
            let at = at as usize;
            seen[at] = true;
            let here = need[at].clone();
            let none = || Registers::new(program.register_count);
            let with = |other: u32| {
                let mut all = here.clone();
                all.join(&live[other as usize]);
                all
            };
            let after = at as u32 + 1;
            match program.ops[at] {
                Op::Look { after: exit, .. } => {
                    flows.push((after, none()));
                    flows.push((exit, here));
                }
                Op::LookNot { after: exit, .. } => {
                    let mut inside = none();
                    inside.join(&live[exit as usize]);
                    flows.push((after, inside));
                    flows.push((exit, here));
                }
                Op::LookEnd { .. } => {}
                Op::Split { first, second } | Op::Choose { first, second, .. }
                    if push[at] != Push::Never =>
                {
                    flows.push((first, with(second)));
                    flows.push((second, here));
                }
                Op::CounterLoop { counter } => {
                    let c = &program.counters[usize::from(counter)];
                    let (first, second) = if c.greedy {
                        (c.body, c.exit)
                    } else {
                        (c.exit, c.body)
                    };
                    flows.push((first, with(second)));
                    flows.push((second, here));
                }
                Op::LoopGreedy { .. } | Op::LoopLazy { .. } | Op::Loop { .. }
                    if push[at] != Push::Never =>
                {
                    flows.push((after, with(after)));
                }
                _ => next(program, at)
                    .into_iter()
                    .for_each(|n| flows.push((n, here.clone()))),
            }
            for (to, registers) in flows.drain(..) {
                if need[to as usize].join(&registers) || !seen[to as usize] {
                    work.push(to);
                }
            }
        }
        let undo: Vec<Vec<u32>> = (0..count)
            .map(|at| {
                let mut all = Vec::new();
                for inner in at..end_of(at).max(at + 1) {
                    for r in writes(program, program.ops[inner]) {
                        if need[at].has(r) && !all.contains(&r) {
                            all.push(r);
                        }
                    }
                }
                all
            })
            .collect();
        for (at, any) in look_pushes.iter_mut().enumerate() {
            if let Op::Look { after, .. } | Op::LookNot { after, .. } = program.ops[at] {
                *any =
                    (at + 1..after as usize).any(|i| push[i] != Push::Never || !undo[i].is_empty());
            }
        }

        let mut flow = Flow {
            live,
            undo,
            push,
            top: vec![Top::Unseen; count],
            label: vec![false; count],
            from: vec![0; count],
            look,
            look_pushes,
            back,
        };
        flow.find_tops(program);
        flow.find_labels(program);
        flow
    }

    /// The topmost entry when an op has pushed old values, but no alternative.
    pub fn top_with_undo(&self, at: usize) -> Top {
        if self.undo[at].is_empty() {
            self.top[at]
        } else {
            Top::Is(Site::Undo(at as u32))
        }
    }

    fn find_tops(&mut self, program: &Program) {
        self.top[0] = Top::Empty;
        let mut work = vec![0u32];
        while let Some(at) = work.pop() {
            let at = at as usize;
            let after = at as u32 + 1;
            let below = self.top_with_undo(at);
            let pushed = match self.push[at] {
                Push::Never => below,
                Push::Always => Top::Is(Site::Choice(at as u32)),
                Push::Maybe => Top::Varies,
            };
            let flows = match program.ops[at] {
                Op::Split { first, second } | Op::Choose { first, second, .. } => {
                    vec![(first, pushed), (second, below)]
                }
                Op::CounterLoop { counter } => {
                    let c = &program.counters[usize::from(counter)];
                    let (first, second) = if c.greedy {
                        (c.body, c.exit)
                    } else {
                        (c.exit, c.body)
                    };
                    vec![(first, pushed), (second, below)]
                }
                Op::Look { after: exit, .. } => vec![(after, below), (exit, below)],
                Op::LookNot { after: exit, .. } => vec![(after, pushed), (exit, below)],
                Op::LookEnd { .. } => Vec::new(),
                _ => next(program, at).into_iter().map(|n| (n, pushed)).collect(),
            };
            for (to, top) in flows {
                let old = self.top[to as usize];
                let new = match old {
                    Top::Unseen => top,
                    _ if old == top => old,
                    _ => Top::Varies,
                };
                if new != old {
                    self.top[to as usize] = new;
                    work.push(to);
                }
            }
        }
    }

    fn find_labels(&mut self, program: &Program) {
        for at in 0..program.ops.len() {
            let after = at as u32 + 1;
            match program.ops[at] {
                Op::Jump { to } => self.label[to as usize] = true,
                Op::Split { first, second } | Op::Choose { first, second, .. } => {
                    self.label[first as usize] |= first != after;
                    self.label[second as usize] = true;
                }
                Op::CounterLoop { counter } => {
                    let c = &program.counters[usize::from(counter)];
                    self.label[c.body as usize] = true;
                    self.label[c.exit as usize] = true;
                }
                Op::LookNot { after, .. } => self.label[after as usize] = true,
                Op::LoopGreedy { .. } | Op::LoopLazy { .. } | Op::Loop { .. }
                    if self.push[at] != Push::Never =>
                {
                    self.label[at + 1] = true;
                }
                _ => {}
            }
        }
        self.label[program.entry] |= program.entry != 0;
        for at in 0..program.ops.len() {
            if self.top[at] != Top::Unseen {
                next(program, at)
                    .into_iter()
                    .for_each(|n| self.from[n as usize] += 1);
            }
        }
    }
}
