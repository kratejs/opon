//! Register allocation.
//!
//! A value has one place for all its life: a register of its class or a spill
//! slot. Lifetimes are sets of ranges, holes included, over the instructions
//! in emission order. Values are placed by weight, which is how often they are
//! used, loops counting for more; so the values of inner loops get registers
//! first and what does not fit lives in memory. Phis are joined with their
//! arguments beforehand where lifetimes allow, which saves the moves.
//!
//! Calls preserve what is live by saving registers around them (see `emit`),
//! so they do not restrict anything here. Nothing but constants lives across a
//! call of JavaScript code: the builder reads registers again after it.

use super::emit::{FLOATS, FLOATS_PRESERVED, GENERAL};
use super::ir::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loc {
    Reg(u8),
    Xmm(u8),
    Spill(u32),
    Const(u64),
    /// In exits: the address of a cell that is made then, by its number, and
    /// an offset.
    Cell(u32, i32),
    None,
}

pub struct Allocation {
    /// Blocks in emission order: rare ones last.
    pub order: Vec<B>,
    pub loc: Vec<Loc>,
    pub slots: u32,
    /// Number of each block's first instruction.
    pub first: Vec<u32>,
    /// For each register, those for doubles past the others: where the lives
    /// of its values start, and the last end of any that starts no later.
    lives: Vec<(Loc, Vec<(u32, u32)>)>,
}

/// Disjoint, ascending, half-open.
type Ranges = Small<(u32, u32), 3>;

fn overlap(a: &[(u32, u32)], b: &[(u32, u32)]) -> bool {
    // One is usually much shorter: look its ranges up in the other.
    let (few, many) = if a.len() < b.len() { (a, b) } else { (b, a) };
    few.iter().any(|r| {
        let next = many.partition_point(|m| m.1 <= r.0);
        many.get(next).is_some_and(|m| m.0 < r.1)
    })
}

/// Sorts ranges and joins those that touch.
fn normalize(r: &mut Ranges) {
    if r.len() < 2 {
        return;
    }
    r.sort_unstable();
    let mut last = 0;
    for i in 1..r.len() {
        let (from, to) = r[i];
        if from <= r[last].1 {
            r[last].1 = r[last].1.max(to);
        } else {
            last += 1;
            r[last] = (from, to);
        }
    }
    r.truncate(last + 1);
}

impl Allocation {
    /// Registers with a value that is needed after the instruction numbered
    /// `index` and was there before it.
    pub fn live_across(&self, index: u32) -> Vec<Loc> {
        let at = 2 * index;
        let live = |lives: &Vec<(u32, u32)>| {
            let before = lives.partition_point(|l| l.0 <= at);
            before > 0 && lives[before - 1].1 > at + 2
        };
        let lives = self.lives.iter();
        lives.filter(|l| live(&l.1)).map(|l| l.0).collect()
    }
}

/// Values an instruction reads. A flag says that the value must not share a
/// register with the result.
fn uses(f: &Func, inst: &Inst, mut each: impl FnMut(V, bool)) {
    let late = !shares(&inst.op);
    for (i, &a) in inst.args.iter().enumerate() {
        // The first operand of a two-address operation may be its result.
        each(
            a,
            late || i > 0 && !matches!(inst.op, Op::Load(..) | Op::LoadIndexed(..)),
        );
    }
    if let Some(s) = inst.state {
        // An exit may come after the result has been written.
        f.state_values(s).for_each(|v| each(v, true));
    }
}

/// Whether the emitter reads the first operand before it writes the result,
/// and no other after it.
fn shares(op: &Op) -> bool {
    matches!(
        op,
        Op::Box
            | Op::UnboxInt
            | Op::UnboxBool
            | Op::ToF64
            | Op::Refine
            | Op::Low32
            | Op::AddRaw(_)
            | Op::BoolToInt
            | Op::Int(_)
            | Op::Float(_)
            | Op::FloatFn(_)
            | Op::Load(..)
            | Op::LoadIndexed(..)
            | Op::CheckShape(_)
            | Op::CheckTy(_)
            | Op::CheckCode(_)
            | Op::Fuel
            | Op::Not
    )
}

pub fn allocate(f: &Func) -> Option<Allocation> {
    let rpo = f.rpo();
    let mut order: Vec<B> = rpo
        .iter()
        .copied()
        .filter(|&b| !f.blocks[b as usize].cold)
        .collect();
    order.extend(rpo.iter().copied().filter(|&b| f.blocks[b as usize].cold));
    let count = f.values.len();
    let mut constant = vec![None; count];
    let mut first = vec![0u32; f.blocks.len()];
    let mut end = vec![0u32; f.blocks.len()];
    let mut next = 0;
    for &b in &order {
        first[b as usize] = next;
        for inst in &f.blocks[b as usize].insts {
            if let Op::Const(bits) = inst.op {
                constant[inst.res as usize] = Some(bits);
            }
        }
        // One more for the end of the block.
        next += f.blocks[b as usize].insts.len() as u32 + 1;
        end[b as usize] = 2 * next;
    }

    // What is live into each block, by going round until nothing changes. Then
    // the lives of all values, from the last instruction to the first.
    let words = count.div_ceil(64);
    let mut live_in = vec![0u64; words * f.blocks.len()];
    // What each block needs from before it, and what it makes.
    let mut needs = vec![0u64; words * f.blocks.len()];
    let mut makes = vec![0u64; words * f.blocks.len()];
    let mut ranges: Vec<Ranges> = vec![Ranges::default(); count];
    let mut weight = vec![0u64; count];
    let is_const = |v: V| constant[v as usize].is_some();
    let mut ends = vec![0u32; count];
    let mut live = vec![0u64; words];
    for &b in &rpo {
        let block = &f.blocks[b as usize];
        let needs = &mut needs[b as usize * words..][..words];
        let makes = &mut makes[b as usize * words..][..words];
        let mut need = |v: V| {
            if !is_const(v) {
                needs[v as usize / 64] |= 1 << (v % 64);
            }
        };
        for inst in &block.insts {
            if inst.res != NO_VALUE {
                makes[inst.res as usize / 64] |= 1 << (inst.res % 64);
            }
            if inst.op != Op::Phi {
                uses(f, inst, |v, _| need(v));
            }
        }
        if let Term::Branch(v, ..) = block.term {
            need(v);
        }
        needs.iter_mut().zip(makes).for_each(|(n, m)| *n &= !*m);
    }
    // Live at the end of a block.
    let live_out = |b: B, live_in: &[u64], live: &mut [u64]| {
        live.fill(0);
        for s in f.succs(b) {
            let s_live = &live_in[s as usize * words..][..words];
            live.iter_mut().zip(s_live).for_each(|(l, s)| *l |= s);
            let next = &f.blocks[s as usize];
            if next.insts.first().is_none_or(|i| i.op != Op::Phi) {
                continue;
            }
            let from = next.preds.iter().position(|&p| p == b);
            for phi in next.insts.iter().take_while(|i| i.op == Op::Phi) {
                let a = phi.args[from.expect("an edge has two ends")];
                if !is_const(a) {
                    live[a as usize / 64] |= 1 << (a % 64);
                }
            }
        }
    };
    loop {
        let mut changed = false;
        for &b in rpo.iter().rev() {
            live_out(b, &live_in, &mut live);
            let at = b as usize * words;
            for (k, &out) in live.iter().enumerate() {
                let now = needs[at + k] | out & !makes[at + k];
                changed |= now != live_in[at + k];
                live_in[at + k] = now;
            }
        }
        if !changed {
            break;
        }
    }
    for &b in rpo.iter().rev() {
        let block = &f.blocks[b as usize];
        live_out(b, &live_in, &mut live);
        let start = 2 * first[b as usize];
        let depth = if block.cold {
            0
        } else {
            1 + block.loop_depth.min(6) as u32
        };
        each_bit(&live, |v| ends[v] = end[b as usize]);
        let need = |v: V, to: u32, live: &mut [u64], ends: &mut [u32], weight: &mut [u64]| {
            if is_const(v) {
                return;
            }
            weight[v as usize] += 1 << (3 * depth);
            if live[v as usize / 64] >> (v % 64) & 1 == 0 {
                ends[v as usize] = to;
            } else {
                ends[v as usize] = ends[v as usize].max(to);
            }
            live[v as usize / 64] |= 1 << (v % 64);
        };
        if let Term::Branch(v, ..) = block.term {
            need(v, end[b as usize], &mut live, &mut ends, &mut weight);
        }
        for (i, inst) in block.insts.iter().enumerate().rev() {
            let at = start + 2 * i as u32;
            let phi = inst.op == Op::Phi;
            if inst.res != NO_VALUE && !is_const(inst.res) {
                let v = inst.res as usize;
                // Phis all start together, before the first instruction.
                let from = if phi { start } else { at + 1 };
                let is_live = live[v / 64] >> (v % 64) & 1 != 0;
                let to = if is_live { ends[v] } else { from + 1 };
                ranges[v].push((from, to.max(from + 1)));
                weight[v] += 1 << (3 * depth);
                live[v / 64] &= !(1 << (v % 64));
            }
            if !phi {
                uses(f, inst, |v, late| {
                    need(
                        v,
                        if late { at + 2 } else { at + 1 },
                        &mut live,
                        &mut ends,
                        &mut weight,
                    );
                });
            }
        }
        each_bit(&live, |v| ranges[v].push((start, ends[v])));
    }
    ranges.iter_mut().for_each(normalize);

    // Join phis and arguments of one class whose lifetimes are apart.
    let mut root: Vec<V> = (0..count as V).collect();
    fn find(root: &mut [V], v: V) -> V {
        let mut r = v;
        while root[r as usize] != r {
            r = root[r as usize];
        }
        root[v as usize] = r;
        r
    }
    let is_float = |v: V| f.repr(v) == Repr::F64;
    let mut joined = ranges.clone();
    let mut by_heat: Vec<B> = order.clone();
    by_heat.sort_by_key(|&b| {
        std::cmp::Reverse((!f.blocks[b as usize].cold, f.blocks[b as usize].loop_depth))
    });
    let mut join = |a: V, b: V, same_bits: bool, root: &mut Vec<V>| {
        if is_const(a) || is_const(b) || is_float(a) != is_float(b) {
            return;
        }
        let (a, b) = (find(root, a), find(root, b));
        if a != b && (same_bits || !overlap(&joined[a as usize], &joined[b as usize])) {
            let more = std::mem::take(&mut joined[b as usize]);
            more.iter().for_each(|&m| joined[a as usize].push(m));
            normalize(&mut joined[a as usize]);
            weight[a as usize] += weight[b as usize];
            root[b as usize] = a;
        }
    };
    // Values with the same bits can always share. They come first, while each
    // class holds nothing else.
    for &b in &by_heat {
        for inst in &f.blocks[b as usize].insts {
            if matches!(
                inst.op,
                Op::Refine | Op::CheckShape(_) | Op::CheckTy(_) | Op::CheckCode(_)
            ) {
                join(inst.res, inst.args[0], true, &mut root);
            }
        }
    }
    for &b in &by_heat {
        for inst in f.blocks[b as usize]
            .insts
            .iter()
            .take_while(|i| i.op == Op::Phi)
        {
            // The way round a loop matters more than the way in.
            inst.args
                .iter()
                .rev()
                .for_each(|&a| join(inst.res, a, false, &mut root));
        }
    }

    // Where a value would like to be: with what it is computed from or moved to.
    let mut hints: Vec<Small<V, 6>> = vec![Small::default(); count];
    for block in &f.blocks {
        for inst in &block.insts {
            let near = match inst.op {
                Op::Phi => &inst.args[..],
                _ if shares(&inst.op) => &inst.args[..inst.args.len().min(1)],
                _ => &[],
            };
            for &a in near.iter().filter(|&&a| !is_const(a)) {
                hints[inst.res as usize].push(a);
                hints[a as usize].push(inst.res);
            }
        }
    }

    let mut values: Vec<V> = (0..count as V)
        .filter(|&v| find(&mut root, v) == v && !joined[v as usize].is_empty())
        .collect();
    // Weight per length, so that long lives do not crowd out busy ones.
    let length = |v: V| {
        joined[v as usize]
            .iter()
            .map(|r| (r.1 - r.0) as u64)
            .sum::<u64>()
            .max(1)
    };
    values.sort_by_cached_key(|&v| (std::cmp::Reverse(weight[v as usize] * 256 / length(v)), v));
    // Places where registers are saved around calls.
    let calls = call_positions(f, &order, &first);
    // Float registers come after the general ones.
    const FIRST_FLOAT: usize = 32;
    let mut taken: Vec<Vec<(u32, u32)>> = vec![Vec::new(); 2 * FIRST_FLOAT];
    let mut spilled: Vec<Vec<(u32, u32)>> = Vec::new();
    let mut place = vec![Loc::None; count];
    for v in values {
        let mine = &joined[v as usize];
        let float = is_float(v);
        let mut regs: Vec<usize> = if float {
            FLOATS.iter().map(|&r| r as usize + FIRST_FLOAT).collect()
        } else {
            GENERAL.iter().map(|&r| r as usize).collect()
        };
        // Those that calls preserve are last, if there are any.
        if !float || FLOATS_PRESERVED {
            let crosses = mine.iter().any(|r| {
                let first = calls.partition_point(|&c| c < r.0);
                calls.get(first).is_some_and(|&c| r.1 > c + 2)
            });
            if crosses {
                regs.reverse();
            }
        }
        let hinted =
            hints[v as usize]
                .iter()
                .filter_map(|&h| match place[find(&mut root, h) as usize] {
                    Loc::Reg(r) => Some(r as usize),
                    Loc::Xmm(r) => Some(r as usize + FIRST_FLOAT),
                    _ => None,
                });
        let hinted: Vec<usize> = hinted.filter(|r| regs.contains(r)).collect();
        let free = hinted
            .iter()
            .chain(&regs)
            .copied()
            .find(|&r| !overlap(&taken[r], mine));
        place[v as usize] = if let Some(r) = free {
            occupy(&mut taken[r], mine);
            if r >= FIRST_FLOAT {
                Loc::Xmm((r - FIRST_FLOAT) as u8)
            } else {
                Loc::Reg(r as u8)
            }
        } else {
            let slot = spilled
                .iter()
                .position(|s| !overlap(s, mine))
                .unwrap_or_else(|| {
                    spilled.push(Vec::new());
                    spilled.len() - 1
                });
            occupy(&mut spilled[slot], mine);
            Loc::Spill(slot as u32)
        };
    }
    let loc: Vec<Loc> = (0..count as V)
        .map(|v| match constant[v as usize] {
            Some(bits) => Loc::Const(bits),
            None => place[find(&mut root, v) as usize],
        })
        .collect();
    let mut lives: Vec<Vec<(u32, u32)>> = vec![Vec::new(); 2 * FIRST_FLOAT];
    for (loc, ranges) in loc.iter().zip(&ranges) {
        match loc {
            Loc::Reg(r) => lives[*r as usize].extend(ranges.iter()),
            Loc::Xmm(x) => lives[*x as usize + FIRST_FLOAT].extend(ranges.iter()),
            _ => {}
        }
    }
    let mut in_use = Vec::new();
    for (r, mut lives) in lives.into_iter().enumerate().filter(|l| !l.1.is_empty()) {
        lives.sort_unstable();
        let mut last = 0;
        for l in &mut lives {
            last = last.max(l.1);
            l.1 = last;
        }
        let loc = if r < FIRST_FLOAT {
            Loc::Reg(r as u8)
        } else {
            Loc::Xmm((r - FIRST_FLOAT) as u8)
        };
        in_use.push((loc, lives));
    }
    Some(Allocation {
        order,
        loc,
        slots: spilled.len() as u32,
        first,
        lives: in_use,
    })
}

/// Calls `f` with the number of each bit that is set.
fn each_bit(words: &[u64], mut f: impl FnMut(usize)) {
    for (i, &word) in words.iter().enumerate() {
        let mut word = word;
        while word != 0 {
            f(i * 64 + word.trailing_zeros() as usize);
            word &= word - 1;
        }
    }
}

/// Adds ranges to others that they do not overlap.
fn occupy(taken: &mut Vec<(u32, u32)>, by: &Ranges) {
    for r in by.iter() {
        let at = taken.partition_point(|t| t.0 < r.0);
        taken.insert(at, *r);
    }
}

/// Positions of instructions that call Rust code on the usual path.
fn call_positions(f: &Func, order: &[B], first: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    for &b in order.iter().filter(|&&b| !f.blocks[b as usize].cold) {
        for (i, inst) in f.blocks[b as usize].insts.iter().enumerate() {
            if matches!(
                inst.op,
                Op::CallLeaf(_) | Op::PureLeaf(_) | Op::CallHelper(..) | Op::CallTest(..)
            ) {
                out.push(2 * (first[b as usize] + i as u32));
            }
        }
    }
    out
}
