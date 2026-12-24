//! Clean-ups after building: values computed twice, values nobody uses, and
//! blocks that only jump. What needs facts about memory has been done while
//! building.

use super::ir::*;

pub fn optimize(f: &mut Func) {
    remove_unreachable(f);
    simplify(f);
    number_values(f);
    remove_dead(f);
    super::escape::replace(f);
    remove_dead(f);
    merge_blocks(f);
}

/// Drops edges from blocks that are never reached.
fn remove_unreachable(f: &mut Func) {
    let mut reached = vec![false; f.blocks.len()];
    f.rpo().iter().for_each(|&b| reached[b as usize] = true);
    for b in 0..f.blocks.len() {
        if !reached[b] {
            f.blocks[b] = Block {
                insts: Vec::new(),
                term: Term::None,
                preds: Vec::new(),
                cold: true,
                loop_depth: 0,
            };
            continue;
        }
        let keep: Vec<bool> = f.blocks[b]
            .preds
            .iter()
            .map(|&p| reached[p as usize])
            .collect();
        if keep.iter().all(|&k| k) {
            continue;
        }
        let mut kept = keep.iter();
        f.blocks[b].preds.retain(|_| *kept.next().unwrap());
        for inst in f.blocks[b].insts.iter_mut().filter(|i| i.op == Op::Phi) {
            let mut kept = keep.iter();
            inst.args.retain(|_| *kept.next().unwrap());
        }
    }
}

/// Replaces values by others everywhere.
pub fn substitute(f: &mut Func, by: &mut [V]) {
    for v in 0..by.len() {
        let mut to = by[v];
        while by[to as usize] != to {
            to = by[to as usize];
        }
        by[v] = to;
    }
    let fix = |v: &mut V| *v = by[*v as usize];
    for block in &mut f.blocks {
        block
            .insts
            .iter_mut()
            .for_each(|i| i.args.iter_mut().for_each(fix));
        if let Term::Branch(v, ..) = &mut block.term {
            fix(v);
        }
    }
    for state in &mut f.states {
        state
            .regs
            .iter_mut()
            .chain(&mut state.clean)
            .for_each(|r| fix(&mut r.1));
        // What the cells hold that an exit has to make.
        state.fields.iter_mut().for_each(|x| fix(&mut x.2));
    }
}

/// Phis whose arguments are all one value.
fn simplify(f: &mut Func) {
    loop {
        let mut by: Vec<V> = (0..f.values.len() as V).collect();
        let mut changed = false;
        for block in &mut f.blocks {
            block.insts.retain(|inst| {
                if inst.op != Op::Phi {
                    return true;
                }
                let mut others = inst.args.iter().filter(|&&a| a != inst.res);
                let Some(&first) = others.next() else {
                    return true;
                };
                let same = others.all(|&a| a == first)
                    && f.values[first as usize].repr == f.values[inst.res as usize].repr;
                if same {
                    by[inst.res as usize] = first;
                    changed = true;
                }
                !same
            });
        }
        if !changed {
            return;
        }
        substitute(f, &mut by);
    }
}

/// Immediate dominators, by position in reverse postorder.
fn dominators(f: &Func, order: &[B]) -> Vec<usize> {
    let mut rank = vec![usize::MAX; f.blocks.len()];
    order
        .iter()
        .enumerate()
        .for_each(|(i, &b)| rank[b as usize] = i);
    let mut idom = vec![usize::MAX; order.len()];
    idom[0] = 0;
    let mut changed = true;
    while changed {
        changed = false;
        for (i, &b) in order.iter().enumerate().skip(1) {
            let mut new = usize::MAX;
            for &p in &f.blocks[b as usize].preds {
                let mut p = rank[p as usize];
                if p == usize::MAX || idom[p] == usize::MAX {
                    continue;
                }
                if new == usize::MAX {
                    new = p;
                    continue;
                }
                while new != p {
                    if new > p {
                        new = idom[new];
                    } else {
                        p = idom[p];
                    }
                }
            }
            if idom[i] != new {
                idom[i] = new;
                changed = true;
            }
        }
    }
    idom
}

/// Gives equal pure operations one value where one dominates the other.
fn number_values(f: &mut Func) {
    let order = f.rpo();
    let idom = dominators(f, &order);
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); order.len()];
    (1..order.len()).for_each(|i| children[idom[i]].push(i));
    let mut by: Vec<V> = (0..f.values.len() as V).collect();
    let mut known: HashMap<(Op, Args, Repr), V> = HashMap::default();
    // Nothing but constants lives across a call of JavaScript code. Values
    // from before one are not there after it to compute with, but constants
    // are, and what is computed from them must not be kept over a call.
    let mut constant = vec![false; f.values.len()];
    let all = || f.blocks.iter().flat_map(|b| &b.insts);
    // Without a call there is nothing to keep them over. Frames are pushed for
    // code that may call, or end in one.
    let calls = all().any(|i| {
        matches!(
            i.op,
            Op::CallJs(_)
                | Op::TailCallJs(_)
                | Op::TailCallAny
                | Op::PushFrames(_)
                | Op::PopFrames(_)
        )
    });
    for inst in all().filter(|_| calls) {
        if matches!(inst.op, Op::Const(_)) {
            constant[inst.res as usize] = true;
        }
    }
    // Entered blocks, with what each has added.
    enum Step {
        Enter(usize),
        Leave(Vec<(Op, Args, Repr)>),
    }
    let mut stack = vec![Step::Enter(0)];
    while let Some(step) = stack.pop() {
        let i = match step {
            Step::Enter(i) => i,
            Step::Leave(keys) => {
                keys.iter().for_each(|k| {
                    known.remove(k);
                });
                continue;
            }
        };
        let mut added = Vec::new();
        let mut insts = std::mem::take(&mut f.blocks[order[i] as usize].insts);
        insts.retain_mut(|inst| {
            if inst.op == Op::Phi {
                return true; // Its arguments may not have been seen yet.
            }
            inst.args.iter_mut().for_each(|a| *a = by[*a as usize]);
            let of_constants = inst.args.iter().all(|&a| constant[a as usize]);
            if !inst.op.is_pure() || of_constants && !matches!(inst.op, Op::Const(_)) {
                return true;
            }
            let info = f.values[inst.res as usize];
            let key = (inst.op, inst.args.clone(), info.repr);
            if let Some(&same) = known.get(&key) {
                by[inst.res as usize] = same;
                return false;
            }
            known.insert(key.clone(), inst.res);
            added.push(key);
            true
        });
        f.blocks[order[i] as usize].insts = insts;
        stack.push(Step::Leave(added));
        stack.extend(children[i].iter().map(|&c| Step::Enter(c)));
    }
    substitute(f, &mut by);
}

/// Removes what has no effect and is not used.
pub fn remove_dead(f: &mut Func) {
    let mut place = vec![(0u32, 0u32); f.values.len()];
    for (b, block) in f.blocks.iter().enumerate() {
        for (i, inst) in block
            .insts
            .iter()
            .enumerate()
            .filter(|i| i.1.res != NO_VALUE)
        {
            place[inst.res as usize] = (b as u32, i as u32);
        }
    }
    let mut live = vec![false; f.values.len()];
    let mut work: Vec<V> = Vec::new();
    for block in &f.blocks {
        for inst in block.insts.iter().filter(|i| i.op.has_effect()) {
            work.extend(inst.args.iter());
            if let Some(s) = inst.state {
                work.extend(f.state_values(s));
            }
        }
        if let Term::Branch(v, ..) = block.term {
            work.push(v);
        }
    }
    while let Some(v) = work.pop() {
        if !std::mem::replace(&mut live[v as usize], true) {
            let (b, i) = place[v as usize];
            let inst = &f.blocks[b as usize].insts[i as usize];
            debug_assert_eq!(inst.res, v, "v{v} is used but not defined");
            if !inst.op.has_effect() {
                work.extend(inst.args.iter());
            }
        }
    }
    for block in &mut f.blocks {
        block
            .insts
            .retain(|i| i.op.has_effect() || live[i.res as usize]);
    }
}

/// Joins blocks with their only successor when that has no other way in.
fn merge_blocks(f: &mut Func) {
    for b in f.rpo() {
        while let Term::Jump(next) = f.blocks[b as usize].term {
            if f.blocks[next as usize].preds.len() != 1 || next == b {
                break;
            }
            let mut taken = std::mem::take(&mut f.blocks[next as usize].insts);
            debug_assert!(
                taken.iter().all(|i| i.op != Op::Phi),
                "one predecessor needs no phi"
            );
            f.blocks[b as usize].insts.append(&mut taken);
            f.blocks[b as usize].cold &= f.blocks[next as usize].cold;
            let term = std::mem::replace(&mut f.blocks[next as usize].term, Term::None);
            f.blocks[next as usize].preds.clear();
            f.blocks[b as usize].term = term;
            for s in f.succs(b).collect::<Vec<_>>() {
                for p in f.blocks[s as usize]
                    .preds
                    .iter_mut()
                    .filter(|p| **p == next)
                {
                    *p = b;
                }
            }
        }
    }
}
