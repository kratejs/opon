//! Generates bytecode from the syntax tree, then refines it with what can
//! follow each op.

use crate::ast::{Assertion, Groups, INFINITE, Node, Tree};
use crate::charset::{self, CharSet};
use crate::class::{ByteSet, Class, Filter};
use crate::hash::FastMap;
use crate::program::{Counter, LoopKind, LoopShape, Op, Prefilter, Program, Start, UNSET};
use crate::{RegexError, prefix};

/// Repetitions are unrolled while the copies stay below this many ops.
const MAX_UNROLLED: usize = 48;
const MAX_OPS: usize = 1 << 24;
/// How many ops to visit to find out what can follow one.
const MAX_FOLLOWED: usize = 128;

const TOO_LARGE: RegexError = RegexError {
    message: "Regular expression too large",
    offset: 0,
};

type Result<T> = std::result::Result<T, RegexError>;

/// Appends the node's units with their masks if it matches one fixed string,
/// up to one ignorable bit in each unit.
pub fn literal(node: &Node, unicode: bool, out: &mut Vec<(u16, u16)>) -> bool {
    let (c, mask) = match node {
        Node::Char { c, mask } => (*c, *mask),
        Node::Set(set) => match *set.ranges() {
            [(a, b)] if a == b => (a, 0),
            [(a, b), (c, d)]
                if a == b && c == d && c < 0x10000 && (a ^ c).is_power_of_two() && a & c == a =>
            {
                (c, a ^ c)
            }
            _ => return false,
        },
        _ => return false,
    };
    // In Unicode mode a lone surrogate must not match half of a pair.
    if unicode && c & 0xFFFF_F800 == 0xD800 {
        return false;
    }
    if c > 0xFFFF {
        out.push(((0xD7C0 + (c >> 10)) as u16, 0));
        out.push(((0xDC00 | c & 0x3FF) as u16, 0));
    } else {
        out.push((c as u16, mask as u16));
    }
    true
}

/// Whether the node can match the empty string, and only that.
#[derive(Clone, Copy, PartialEq)]
enum Width {
    Zero,
    Nullable,
    Some,
}

fn width(node: &Node) -> Width {
    match node {
        Node::Empty | Node::Look { .. } | Node::Assert(_) | Node::Repeat { max: 0, .. } => {
            Width::Zero
        }
        Node::Char { .. } | Node::Set(_) => Width::Some,
        Node::BackReference { .. } => Width::Nullable,
        Node::Capture { body, .. } => width(body),
        Node::Repeat { min: 0, body, .. } => match width(body) {
            Width::Zero => Width::Zero,
            _ => Width::Nullable,
        },
        Node::Repeat { body, .. } => width(body),
        Node::Cat(nodes) => nodes
            .iter()
            .map(width)
            .fold(Width::Zero, |a, b| match (a, b) {
                (Width::Some, _) | (_, Width::Some) => Width::Some,
                (Width::Zero, Width::Zero) => Width::Zero,
                _ => Width::Nullable,
            }),
        Node::Alt(nodes) => {
            let mut widths = nodes.iter().map(width);
            let first = widths.next().unwrap_or(Width::Zero);
            if widths.all(|w| w == first) {
                first
            } else {
                Width::Nullable
            }
        }
    }
}

/// Whether an iteration of `node` could observe groups left over from the
/// previous one: some group may stay unset, or is referred to.
fn needs_clear(node: &Node) -> bool {
    match node {
        Node::BackReference { .. } => true,
        Node::Capture { body, .. } => needs_clear(body),
        Node::Cat(nodes) => nodes.iter().any(needs_clear),
        // Conservative: a reference with no group in sight is harmless.
        Node::Alt(nodes) => nodes.iter().any(|n| has_captures(n) || needs_clear(n)),
        Node::Repeat {
            min, groups, body, ..
        } => (*min == 0 && !groups.is_empty()) || needs_clear(body),
        Node::Look { body, .. } => needs_clear(body),
        _ => false,
    }
}

fn has_captures(node: &Node) -> bool {
    match node {
        Node::Capture { .. } => true,
        Node::Repeat { groups, .. } | Node::Look { groups, .. } => !groups.is_empty(),
        Node::Cat(nodes) | Node::Alt(nodes) => nodes.iter().any(has_captures),
        _ => false,
    }
}

/// Roughly the number of ops for a node.
fn size(node: &Node) -> usize {
    match node {
        Node::Empty => 0,
        Node::Char { .. } | Node::Set(_) | Node::BackReference { .. } | Node::Assert(_) => 1,
        Node::Capture { body, .. } | Node::Look { body, .. } => size(body) + 2,
        Node::Cat(nodes) => nodes.iter().map(size).sum(),
        Node::Alt(nodes) => nodes.iter().map(|n| size(n) + 2).sum(),
        Node::Repeat { min, max, body, .. } => {
            let copies = if *max == INFINITE {
                min.saturating_add(1)
            } else {
                *max
            } as usize;
            let once = size(body) + 1;
            let unrolled = once.saturating_mul(copies);
            if unrolled > MAX_UNROLLED {
                once + 4
            } else {
                unrolled + 1
            }
        }
    }
}

/// The characters a node can start with; `None` if it may match nothing or
/// that is hard to tell.
fn first_set(node: &Node) -> Option<CharSet> {
    match node {
        Node::Char { .. } | Node::Set(_) => single(node),
        Node::Capture { body, .. } => first_set(body),
        Node::Repeat { min, max, body, .. } if *min > 0 && *max > 0 => first_set(body),
        Node::Cat(nodes) => first_set(nodes.first()?),
        Node::Alt(nodes) => nodes
            .iter()
            .try_fold(CharSet::default(), |all, n| Some(all.union(&first_set(n)?))),
        _ => None,
    }
}

/// Rewrites `(?:A|B)*`, where `A` is one character that `B` cannot start with,
/// to `A*(?:BA*)*`. Both try the same matches in the same order, but the
/// second has fast loops for the runs of `A`; think of `(?:[^"\\]|\\.)*`.
fn unroll_runs(body: &Node, back: bool) -> Option<Node> {
    let Node::Alt(nodes) = body else { return None };
    // What precedes would have to be disjoint if matching goes backwards.
    if back {
        return None;
    }
    let mut run = None;
    let mut others = Vec::new();
    for n in nodes {
        match single(n) {
            Some(set) if run.is_none() => run = Some(set),
            _ => others.push(n.clone()),
        }
    }
    let run = run?;
    for n in &others {
        if first_set(n)?
            .ranges()
            .iter()
            .any(|&(a, b)| run.intersects(a, b))
        {
            return None;
        }
    }
    let star = |body: Node| Node::Repeat {
        min: 0,
        max: INFINITE,
        greedy: true,
        groups: Groups { first: 0, end: 0 },
        body: Box::new(body),
    };
    let others = if others.len() == 1 {
        others.remove(0)
    } else {
        Node::Alt(others)
    };
    let runs = star(Node::Set(run));
    Some(Node::Cat(vec![
        runs.clone(),
        star(Node::Cat(vec![others, runs])),
    ]))
}

struct Emitter {
    ops: Vec<Op>,
    sets: Vec<CharSet>,
    set_ids: FastMap<CharSet, u16>,
    units: Vec<u16>,
    counters: Vec<Counter>,
    registers: u32,
    unicode: bool,
}

impl Emitter {
    fn push(&mut self, op: Op) -> usize {
        self.ops.push(op);
        self.ops.len() - 1
    }

    fn here(&self) -> u32 {
        self.ops.len() as u32
    }

    fn register(&mut self) -> u32 {
        self.registers += 1;
        self.registers - 1
    }

    fn class(&mut self, set: &CharSet) -> Result<u16> {
        if let Some(&id) = self.set_ids.get(set) {
            return Ok(id);
        }
        let id = u16::try_from(self.sets.len()).map_err(|_| TOO_LARGE)?;
        self.sets.push(set.clone());
        self.set_ids.insert(set.clone(), id);
        Ok(id)
    }

    fn is_wide(&self, set: &CharSet) -> bool {
        self.unicode && !set.is_unit_only()
    }

    /// Emits a string of units, given in text order.
    fn literal(&mut self, text: &[(u16, u16)], back: bool) {
        match *text {
            [] => return,
            [(value, mask)] if !back => {
                self.push(Op::Unit { value, mask });
                return;
            }
            _ => {}
        }
        let (at, len) = (self.units.len() as u32, text.len() as u32);
        if back || text.iter().any(|u| u.1 != 0) {
            self.units
                .extend(text.iter().flat_map(|&(value, mask)| [value, mask]));
            self.push(Op::LiteralMasked { at, len, back });
            return;
        }
        self.units.extend(text.iter().map(|u| u.0));
        let op = if text.iter().any(|u| u.0 > 0xFF) {
            Op::LiteralUtf16 { at, len }
        } else {
            Op::Literal { at, len }
        };
        self.push(op);
    }

    fn emit(&mut self, node: &Node, back: bool) -> Result<()> {
        if self.ops.len() > MAX_OPS {
            return Err(TOO_LARGE);
        }
        let mut text = Vec::new();
        if literal(node, self.unicode, &mut text) {
            self.literal(&text, back);
            return Ok(());
        }
        match node {
            Node::Empty => {}
            Node::Char { c, .. } => return self.set(&CharSet::single(*c), back),
            Node::Set(set) if set.is_empty() => {
                self.push(Op::Fail);
            }
            Node::Set(set) => return self.set(set, back),
            Node::Cat(nodes) => return self.cat(nodes, back),
            Node::Alt(nodes) => {
                let mut jumps = Vec::new();
                for (i, n) in nodes.iter().enumerate() {
                    if i + 1 == nodes.len() {
                        self.emit(n, back)?;
                        break;
                    }
                    let split = self.push(Op::Fail);
                    self.emit(n, back)?;
                    jumps.push(self.push(Op::Fail));
                    let second = self.here();
                    self.ops[split] = Op::Split {
                        first: split as u32 + 1,
                        second,
                    };
                }
                let to = self.here();
                for j in jumps {
                    self.ops[j] = Op::Jump { to };
                }
            }
            Node::Capture { index, body } => {
                let (start, end) = (index * 2, index * 2 + 1);
                self.push(Op::Save {
                    register: if back { end } else { start },
                });
                self.emit(body, back)?;
                self.push(Op::Save {
                    register: if back { start } else { end },
                });
            }
            Node::Repeat {
                min,
                max,
                greedy,
                groups,
                body,
            } => {
                return self.repeat(*min, *max, *greedy, *groups, body, back);
            }
            Node::Look {
                behind,
                negated,
                groups,
                body,
            } => {
                let register = self.register();
                self.register();
                let head = self.push(Op::Fail);
                self.emit(body, *behind)?;
                self.push(if *negated {
                    Op::LookNotEnd { register }
                } else {
                    Op::LookEnd {
                        register,
                        captures: !groups.is_empty(),
                    }
                });
                let after = self.here();
                self.ops[head] = if *negated {
                    Op::LookNot {
                        register,
                        after,
                        behind: *behind,
                    }
                } else {
                    Op::Look {
                        register,
                        after,
                        behind: *behind,
                    }
                };
            }
            Node::BackReference {
                target,
                ignore_case,
            } => {
                let target = u16::try_from(*target).map_err(|_| TOO_LARGE)?;
                self.push(Op::BackReference {
                    target,
                    ignore_case: *ignore_case,
                    back,
                });
            }
            Node::Assert(a) => {
                self.push(Op::Assert(*a));
            }
        }
        Ok(())
    }

    fn set(&mut self, set: &CharSet, back: bool) -> Result<()> {
        let class = self.class(set)?;
        let wide = self.is_wide(set);
        self.push(if wide || back {
            Op::SetAny { class, wide, back }
        } else {
            Op::Set { class }
        });
        Ok(())
    }

    /// A sequence; runs of literal characters become one op.
    fn cat(&mut self, nodes: &[Node], back: bool) -> Result<()> {
        let mut text: Vec<(u16, u16)> = Vec::new();
        for i in 0..nodes.len() {
            let node = &nodes[if back { nodes.len() - 1 - i } else { i }];
            let mut units = Vec::new();
            if literal(node, self.unicode, &mut units) {
                if back {
                    units.reverse();
                }
                text.extend(units);
                continue;
            }
            self.flush(&mut text, back);
            self.emit(node, back)?;
        }
        self.flush(&mut text, back);
        Ok(())
    }

    fn flush(&mut self, text: &mut Vec<(u16, u16)>, back: bool) {
        if back {
            text.reverse();
        }
        self.literal(text, back);
        text.clear();
    }

    fn repeat(
        &mut self,
        min: u32,
        max: u32,
        greedy: bool,
        groups: Groups,
        body: &Node,
        back: bool,
    ) -> Result<()> {
        if max == 0 {
            return Ok(());
        }
        let width = width(body);
        let clear = !groups.is_empty() && needs_clear(body);
        if width == Width::Zero {
            // Optional iterations would match nothing and so are rejected,
            // and repeating a mandatory one changes nothing.
            if min > 0 {
                self.iteration(groups, clear, body, back)?;
            }
            return Ok(());
        }
        if let Some(set) = single(body) {
            let class = self.class(&set)?;
            let wide = self.is_wide(&set);
            let kind = if greedy {
                LoopKind::Greedy
            } else {
                LoopKind::Lazy
            };
            if set.is_empty() && min == 0 {
                return Ok(());
            }
            self.push(if min == max && !wide && !back {
                Op::SetRun { class, count: min }
            } else if min == max {
                let shape = LoopShape {
                    kind: LoopKind::Possessive,
                    wide,
                    back,
                };
                Op::Loop {
                    shape,
                    class,
                    filter: 0,
                    min,
                    max,
                }
            } else if wide || back {
                let shape = LoopShape { kind, wide, back };
                Op::Loop {
                    shape,
                    class,
                    filter: 0,
                    min,
                    max,
                }
            } else if greedy {
                Op::LoopGreedy {
                    class,
                    filter: 0,
                    min,
                    max,
                }
            } else {
                Op::LoopLazy {
                    class,
                    filter: 0,
                    min,
                    max,
                }
            });
            return Ok(());
        }
        if greedy
            && max == INFINITE
            && min <= 1
            && groups.is_empty()
            && let Some(star) = unroll_runs(body, back)
        {
            if min == 1 {
                self.emit(body, back)?;
            }
            return self.emit(&star, back);
        }
        let optional = if max == INFINITE { 1 } else { max - min };
        let copies = (min as usize).saturating_add(optional as usize);
        if (size(body) + 2).saturating_mul(copies) > MAX_UNROLLED && copies > 1 {
            return self.counted(min, max, greedy, clear, groups, body, back);
        }
        if max == INFINITE && min > 0 && width == Width::Some {
            // The last mandatory copy doubles as the body of the loop.
            for _ in 1..min {
                self.iteration(groups, clear, body, back)?;
            }
            let top = self.here();
            self.iteration(groups, clear, body, back)?;
            self.split_to(top, greedy);
            return Ok(());
        }
        for _ in 0..min {
            self.iteration(groups, clear, body, back)?;
        }
        let position = if width == Width::Some {
            None
        } else {
            Some(self.register())
        };
        let mut exits = Vec::new();
        for _ in 0..optional {
            exits.push(self.push(Op::Fail));
            let top = self.here();
            if let Some(register) = position {
                self.push(Op::Save { register });
            }
            self.iteration(groups, clear, body, back)?;
            if let Some(register) = position {
                self.push(Op::Progress { register });
            }
            if max == INFINITE {
                self.split_to(top, greedy);
            }
        }
        let exit = self.here();
        for at in exits {
            let enter = at as u32 + 1;
            self.ops[at] = ordered(greedy, enter, exit);
        }
        Ok(())
    }

    /// The end of a loop: back to `top` or on.
    fn split_to(&mut self, top: u32, greedy: bool) {
        let next = self.here() + 1;
        self.push(ordered(greedy, top, next));
    }

    fn iteration(&mut self, groups: Groups, clear: bool, body: &Node, back: bool) -> Result<()> {
        if clear {
            self.push(Op::Clear {
                from: groups.first * 2,
                to: groups.end * 2,
            });
        }
        self.emit(body, back)
    }

    #[expect(clippy::too_many_arguments)]
    fn counted(
        &mut self,
        min: u32,
        max: u32,
        greedy: bool,
        clear: bool,
        groups: Groups,
        body: &Node,
        back: bool,
    ) -> Result<()> {
        let nullable = width(body) != Width::Some;
        let register = self.register();
        let position = if nullable { self.register() } else { UNSET };
        let id = u16::try_from(self.counters.len()).map_err(|_| TOO_LARGE)?;
        self.counters.push(Counter {
            register,
            min,
            max,
            greedy,
            position,
            body: 0,
            exit: 0,
        });
        self.push(Op::CounterInit { counter: id });
        let head = self.here();
        self.push(Op::CounterLoop { counter: id });
        let enter = self.here();
        self.push(Op::CounterEnter { counter: id });
        self.iteration(groups, clear, body, back)?;
        if nullable {
            self.push(Op::CounterProgress { counter: id });
        }
        self.push(Op::Jump { to: head });
        let exit = self.here();
        let c = &mut self.counters[usize::from(id)];
        (c.body, c.exit) = (enter, exit);
        Ok(())
    }
}

fn ordered(greedy: bool, more: u32, less: u32) -> Op {
    if greedy {
        Op::Split {
            first: more,
            second: less,
        }
    } else {
        Op::Split {
            first: less,
            second: more,
        }
    }
}

/// The set of a node that always matches one character and captures nothing.
fn single(node: &Node) -> Option<CharSet> {
    match node {
        Node::Set(set) => Some(set.clone()),
        Node::Char { c, mask: 0 } => Some(CharSet::single(*c)),
        Node::Char { c, mask } => {
            Some(CharSet::from_ranges(vec![(c & !mask, c & !mask), (*c, *c)]))
        }
        _ => None,
    }
}

/// The op behind a loop, and the properties of the loop that matter there.
#[derive(Clone, Copy)]
struct LoopEnd {
    at: u32,
    back: bool,
    min: u32,
    greedy: bool,
}

/// [`Follow::filter`] for a finished program.
pub fn follow(program: &Program, at: u32, back: bool) -> Filter {
    let follow = Follow {
        ops: &program.ops,
        classes: &program.classes,
        counters: &program.counters,
        units: &program.units,
    };
    follow.filter(at, back)
}

/// Computes what can follow an op.
struct Follow<'a> {
    ops: &'a [Op],
    classes: &'a [Class],
    counters: &'a [Counter],
    units: &'a [u16],
}

impl Follow<'_> {
    /// A condition that the next unit (the previous one if `back`) must meet
    /// for the program to succeed from `at`.
    fn filter(&self, at: u32, back: bool) -> Filter {
        let mut all = Filter::default();
        let mut seen = Vec::new();
        let mut open = vec![at];
        let newline = || {
            let set = charset::line_terminators();
            Filter {
                bytes: ByteSet::from_set(&set),
                high: true,
                end: true,
            }
        };
        let end = Filter {
            end: true,
            ..Filter::default()
        };
        while let Some(at) = open.pop() {
            if seen.contains(&at) {
                continue;
            }
            seen.push(at);
            if seen.len() > MAX_FOLLOWED || all == Filter::ANY {
                return Filter::ANY;
            }
            let next = at + 1;
            let class = |c: u16| Filter::from_class(&self.classes[usize::from(c)]);
            let add = match self.ops[at as usize] {
                Op::Fail => Filter::default(),
                Op::Match
                | Op::BackReference { .. }
                | Op::LookEnd { .. }
                | Op::LookNotEnd { .. } => return Filter::ANY,
                Op::Unit { value, mask } => unit_filter(value, mask),
                Op::Literal { at, .. } | Op::LiteralUtf16 { at, .. } => {
                    unit_filter(self.units[at as usize], 0)
                }
                Op::LiteralMasked { at, len, back } => {
                    let i = at as usize + if back { 2 * len as usize - 2 } else { 0 };
                    unit_filter(self.units[i], self.units[i + 1])
                }
                Op::Set { class: c } | Op::SetAny { class: c, .. } => class(c),
                Op::SetRun {
                    class: c,
                    count: min,
                }
                | Op::LoopPossessive { class: c, min, .. }
                | Op::LoopGreedy { class: c, min, .. }
                | Op::LoopLazy { class: c, min, .. }
                | Op::Loop { class: c, min, .. } => {
                    if min == 0 {
                        open.push(next);
                    }
                    class(c)
                }
                Op::Jump { to } => {
                    open.push(to);
                    continue;
                }
                Op::Split { first, second } | Op::Choose { first, second, .. } => {
                    open.extend([first, second]);
                    continue;
                }
                Op::Look { after, behind, .. } => {
                    open.push(if behind == back { next } else { after });
                    continue;
                }
                Op::LookNot { after, .. } => {
                    open.push(after);
                    continue;
                }
                Op::CounterLoop { counter } => {
                    let c = &self.counters[usize::from(counter)];
                    open.extend([c.body, c.exit]);
                    continue;
                }
                Op::Assert(Assertion::InputEnd) if !back => end,
                Op::Assert(Assertion::LineEnd | Assertion::InputEndOrFinalNewline) if !back => {
                    newline()
                }
                Op::Assert(Assertion::InputStart) if back => end,
                Op::Assert(Assertion::LineStart) if back => newline(),
                Op::Save { .. }
                | Op::Clear { .. }
                | Op::Progress { .. }
                | Op::CounterInit { .. }
                | Op::CounterEnter { .. }
                | Op::CounterProgress { .. }
                | Op::Assert(_) => {
                    open.push(next);
                    continue;
                }
            };
            all.union(&add);
        }
        all
    }

    /// Whether a loop over `set` that ends at `at` and consumed something can
    /// only succeed by consuming all it can.
    fn is_possessive(&self, set: &CharSet, class: &Class, from: LoopEnd) -> bool {
        let LoopEnd {
            at,
            back,
            min,
            greedy,
        } = from;
        if self.filter(at, back).excludes(class) {
            return true;
        }
        // `\w+\b`: there is no boundary inside the run.
        let mut at = at as usize;
        while matches!(self.ops[at], Op::Save { .. }) {
            at += 1;
        }
        match self.ops[at] {
            // Nothing can fail any more, so no exit but the first is taken.
            Op::Match => greedy,
            Op::Assert(Assertion::WordBoundary {
                negated: false,
                folding,
            }) if min > 0 => {
                let word = charset::word(folding);
                let inside = set.intersection(&word);
                inside.is_empty() || inside == *set
            }
            _ => false,
        }
    }
}

fn unit_filter(value: u16, mask: u16) -> Filter {
    let mut f = Filter {
        high: value > 0xFF,
        ..Filter::default()
    };
    for c in [value, value & !mask] {
        if let Ok(b) = u8::try_from(c) {
            f.bytes.insert(b);
        }
    }
    f
}

/// Collects distinct filters, or pairs of them.
#[derive(Default)]
struct Filters {
    all: Vec<Filter>,
    ids: FastMap<(Filter, Option<Filter>), u16>,
}

impl Filters {
    fn add(&mut self, a: Filter, b: Option<Filter>) -> Result<u16> {
        if let Some(&id) = self.ids.get(&(a, b)) {
            return Ok(id);
        }
        let id = u16::try_from(self.all.len()).map_err(|_| TOO_LARGE)?;
        self.all.push(a);
        self.all.extend(b);
        self.ids.insert((a, b), id);
        Ok(id)
    }
}

pub fn emit(tree: &Tree, unicode: bool) -> Result<Program> {
    let slot_count = tree.group_count * 2;
    let mut e = Emitter {
        ops: Vec::new(),
        sets: Vec::new(),
        set_ids: FastMap::default(),
        units: Vec::new(),
        counters: Vec::new(),
        registers: slot_count,
        unicode,
    };
    e.emit(&tree.root, false)?;
    e.push(Op::Match);
    let backwards = directions(&e.ops);
    let classes: Vec<Class> = e.sets.iter().map(Class::new).collect();
    let mut filters = Filters::default();
    // Refining an op only narrows how it gets where it went before, so
    // filters computed from the original ops stay right.
    let mut ops = e.ops.clone();
    let follow = Follow {
        ops: &e.ops,
        classes: &classes,
        counters: &e.counters,
        units: &e.units,
    };
    for (i, op) in ops.iter_mut().enumerate() {
        let next = i as u32 + 1;
        let class_of = |c: u16| (&e.sets[usize::from(c)], &classes[usize::from(c)]);
        let greedy = matches!(op, Op::LoopGreedy { .. });
        match *op {
            Op::Split { first, second } => {
                let back = backwards[i];
                let (a, b) = (follow.filter(first, back), follow.filter(second, back));
                if a != Filter::ANY || b != Filter::ANY {
                    let filter = filters.add(a, Some(b))?;
                    *op = Op::Choose {
                        first,
                        second,
                        filter,
                        back,
                    };
                }
            }
            Op::LoopGreedy {
                class,
                ref mut filter,
                min,
                max,
            }
            | Op::LoopLazy {
                class,
                ref mut filter,
                min,
                max,
            } => {
                let (set, c) = class_of(class);
                let end = LoopEnd {
                    at: next,
                    back: false,
                    min,
                    greedy,
                };
                if follow.is_possessive(set, c, end) {
                    *op = Op::LoopPossessive { class, min, max };
                } else {
                    *filter = filters.add(follow.filter(next, false), None)?;
                }
            }
            Op::Loop {
                ref mut shape,
                class,
                ref mut filter,
                min,
                ..
            } => {
                let (set, c) = class_of(class);
                let greedy = shape.kind == LoopKind::Greedy;
                let end = LoopEnd {
                    at: next,
                    back: shape.back,
                    min,
                    greedy,
                };
                if follow.is_possessive(set, c, end) {
                    shape.kind = LoopKind::Possessive;
                } else {
                    *filter = filters.add(follow.filter(next, shape.back), None)?;
                }
            }
            _ => {}
        }
    }
    let first = follow.filter(0, false);
    let mut start = prefix::start(&tree.root);
    let mut entry = 0;
    let (mut prefilter, mut prefilter_shift, mut required) = (Prefilter::None, 0, None);
    if start == Start::Anywhere {
        (prefilter, prefilter_shift) = prefix::prefilter(&tree.root, unicode);
        if !matches!(prefilter, Prefilter::Pair(..)) {
            required = prefix::required(&tree.root, unicode);
        }
        let begin = ops.iter().position(|op| !matches!(op, Op::Save { .. }));
        if let Some(begin) = begin
            && matches!(prefilter, Prefilter::None)
            && let Op::Assert(Assertion::WordBoundary {
                negated: false,
                folding: false,
            }) = ops[begin]
            && follow.filter(begin as u32 + 1, false).is_word()
        {
            start = Start::Word;
            // The scan has checked the boundary.
            entry = if begin == 0 { 1 } else { 0 };
        }
    }
    let leading_loop = if tree.references.is_empty() && start == Start::Anywhere {
        leading_loop(&ops)
    } else {
        None
    };
    let start_classes = match start {
        Start::Line => vec![charset::line_terminators().complement()],
        Start::Word => vec![charset::word(false), charset::word(false).complement()],
        _ => Vec::new(),
    };
    let start_classes = start_classes.iter().map(Class::new).collect();
    Ok(Program {
        ops: ops.into(),
        classes: classes.into(),
        filters: filters.all.into(),
        bytes: e.units.iter().map(|&u| u as u8).collect(),
        units: e.units.into(),
        counters: e.counters.into(),
        references: tree.references.iter().map(|r| r[..].into()).collect(),
        register_count: e.registers as usize,
        slot_count: slot_count as usize,
        unicode,
        start,
        entry,
        start_classes,
        first,
        prefilter,
        prefilter_shift,
        required,
        leading_loop,
    })
}

/// The class of the unbounded loop that all alternatives start with.
fn leading_loop(ops: &[Op]) -> Option<(u16, bool)> {
    let mut open = vec![0];
    let mut found = None;
    while let Some(at) = open.pop() {
        let class = match ops[at] {
            Op::Save { .. } => {
                open.push(at + 1);
                continue;
            }
            // Only forward, so that this ends.
            Op::Split { first, second } | Op::Choose { first, second, .. }
                if first as usize > at && second as usize > at =>
            {
                open.extend([first as usize, second as usize]);
                continue;
            }
            Op::LoopPossessive {
                class,
                max: INFINITE,
                ..
            }
            | Op::LoopGreedy {
                class,
                max: INFINITE,
                ..
            }
            | Op::LoopLazy {
                class,
                max: INFINITE,
                ..
            } => (class, false),
            Op::Loop {
                class,
                max: INFINITE,
                shape,
                ..
            } => (class, shape.wide),
            _ => return None,
        };
        if *found.get_or_insert(class) != class {
            return None;
        }
    }
    found
}

/// For each op, whether it runs inside a lookbehind.
fn directions(ops: &[Op]) -> Vec<bool> {
    let mut stack = Vec::new();
    let mut back = false;
    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        out.push(back);
        match op {
            Op::Look { behind, .. } | Op::LookNot { behind, .. } => {
                stack.push(back);
                back = *behind;
            }
            Op::LookEnd { .. } | Op::LookNotEnd { .. } => back = stack.pop().unwrap_or(false),
            _ => {}
        }
    }
    out
}
