//! Clean-ups after building: values computed twice, values nobody uses, and
//! blocks that only jump. What needs facts about memory has been done while
//! building.

use super::ir::*;

pub fn optimize(f: &mut Func) {
    remove_unreachable(f);
    simplify(f);
    number_values(f);
    remove_dead(f);
    relax_mul_zero_sign(f);
    fuse_concat(f);
    remove_dead(f);
    super::escape::replace(f);
    remove_dead(f);
    merge_blocks(f);
}

/// Fuses adjacent string concatenations `((a + b) + c)` in the same block
/// into a single `native::concat_parts` call, avoiding intermediate string
/// allocations when the intermediate result is only used by the next concat.
fn fuse_concat(f: &mut Func) {
    use opon_vm::Value;
    use opon_vm::native;
    let concat_addr = Address::of6(native::concat_parts);
    let n = f.values.len();
    let mut ir_uses = vec![0u32; n];
    let mut state_uses = vec![0u32; n];
    for block in &f.blocks {
        for inst in &block.insts {
            for &a in inst.args.iter() {
                ir_uses[a as usize] += 1;
            }
        }
        if let Term::Branch(v, ..) = block.term {
            ir_uses[v as usize] += 1;
        }
    }
    for state in &f.states {
        for &(_, v) in state.regs.iter().chain(&state.clean) {
            state_uses[v as usize] += 1;
        }
        for &(_, _, v) in &state.fields {
            state_uses[v as usize] += 1;
        }
    }

    let mut empty_const: Option<V> = None;
    for b in 0..f.blocks.len() {
        let mut i = 0;
        while i + 3 < f.blocks[b].insts.len() {
            // Pattern:
            //   i+0: v_mid_raw = Concat(a, b)  OR  CallLeaf(concat_parts)(parts...)
            //   i+1: v_mid     = CheckTy(STRING) v_mid_raw  (state s1)
            //   i+2: v_out_raw = Concat(v_mid, c)
            //   i+3: v_out     = CheckTy(STRING) v_out_raw  (state s2)
            let inst0 = &f.blocks[b].insts[i];
            let inst1 = &f.blocks[b].insts[i + 1];
            let inst2 = &f.blocks[b].insts[i + 2];
            let inst3 = &f.blocks[b].insts[i + 3];
            let parts0: Option<Vec<V>> = match &inst0.op {
                Op::Concat => Some(inst0.args.iter().copied().collect()),
                Op::CallLeaf(leaf) if leaf.address == concat_addr => {
                    let mut p = Vec::new();
                    for &a in inst0.args.iter() {
                        if let Some(Op::Const(bits)) = f
                            .blocks[0]
                            .insts
                            .iter()
                            .find(|c| c.res == a)
                            .map(|c| &c.op)
                            && *bits == Value::EMPTY.0
                        {
                            break;
                        }
                        p.push(a);
                    }
                    Some(p)
                }
                _ => None,
            };
            let Some(mut parts) = parts0 else {
                i += 1;
                continue;
            };
            if parts.len() >= native::MAX_PARTS {
                i += 1;
                continue;
            }
            let ok = inst1.op == Op::CheckTy(Ty::STRING)
                && inst1.args.len() == 1
                && inst1.args[0] == inst0.res
                && inst1.state.is_some()
                && inst2.op == Op::Concat
                && inst2.args.len() == 2
                && inst2.args[0] == inst1.res
                && inst3.op == Op::CheckTy(Ty::STRING)
                && inst3.args.len() == 1
                && inst3.args[0] == inst2.res
                && inst3.state.is_some()
                && ir_uses[inst0.res as usize] == 1
                && state_uses[inst0.res as usize] == 0
                && ir_uses[inst1.res as usize] == 1;
            if !ok {
                i += 1;
                continue;
            }
            // `inst1.res` must not be referenced by any state other than `inst3.state`.
            let s2 = inst3.state.unwrap();
            let in_s2 = f.states[s2 as usize]
                .regs
                .iter()
                .chain(&f.states[s2 as usize].clean)
                .filter(|&&(_, v)| v == inst1.res)
                .count() as u32
                + f.states[s2 as usize]
                    .fields
                    .iter()
                    .filter(|&&(_, _, v)| v == inst1.res)
                    .count() as u32;
            if state_uses[inst1.res as usize] != in_s2 {
                i += 1;
                continue;
            }
            let s1 = inst1.state.unwrap();
            let c = inst2.args[1];
            // Also verify `c` is not defined after `s1` (it's already live before `inst2`,
            // and `inst0`/`inst1` are pure string concat + bounds check, so `c` is live at `s1`!).
            parts.push(c);
            let empty = *empty_const.get_or_insert_with(|| {
                // Reuse existing EMPTY constant in b0 if present, else add one.
                if let Some(inst) = f.blocks[0]
                    .insts
                    .iter()
                    .find(|x| matches!(x.op, Op::Const(bits) if bits == Value::EMPTY.0) && f.values[x.res as usize].repr == Repr::Word)
                {
                    return inst.res;
                }
                let v = f.value(Repr::Word, Ty::INTERNAL);
                f.blocks[0].insts.insert(
                    0,
                    Inst {
                        res: v,
                        op: Op::Const(Value::EMPTY.0),
                        args: Args::NONE,
                        state: None,
                    },
                );
                v
            });
            let mut args = Args::NONE;
            for k in 0..native::MAX_PARTS {
                args.push(parts.get(k).copied().unwrap_or(empty));
            }
            // Replace inst2 with CallLeaf(concat_parts), redirect inst3's state to s1,
            // and remove inst0 + inst1!
            let leaf = Leaf {
                address: concat_addr,
                name: "concat_parts",
                pure: false,
            };
            f.blocks[b].insts[i + 2].op = Op::CallLeaf(leaf);
            f.blocks[b].insts[i + 2].args = args;
            f.blocks[b].insts[i + 3].state = Some(s1);
            // Drop inst0 and inst1 (inst0..=inst1) so the next iteration can fuse further!
            f.blocks[b].insts.drain(i..i + 2);
            // Stay at index `i` so a 4th/5th concat in the chain also fuses!
        }
    }
}

/// Turns `IntChecked(Mul)` whose product always fits in `i32` (so only `-0`
/// is checked) into plain `Int(Mul)` when `-0` can never be observed.
fn relax_mul_zero_sign(f: &mut Func) {
    let n = f.values.len();
    // Track whether a value is observed in any exit state or `-0`-sensitive op.
    let mut sensitive = vec![false; n];
    for state in &f.states {
        for &(_, v) in state.regs.iter().chain(&state.clean) {
            sensitive[v as usize] = true;
        }
        for &(_, _, v) in &state.fields {
            sensitive[v as usize] = true;
        }
    }
    for block in &f.blocks {
        for inst in &block.insts {
            let safe = matches!(
                inst.op,
                Op::Int(
                    IntOp::And | IntOp::Or | IntOp::Xor | IntOp::Shl | IntOp::Sar | IntOp::Shr
                ) | Op::Cmp(_)
                    | Op::CheckInt { zero_sign: false }
            );
            if !safe {
                for &a in inst.args.iter() {
                    sensitive[a as usize] = true;
                }
            }
        }
        if let Term::Branch(v, ..) = block.term {
            sensitive[v as usize] = true;
        }
    }
    for block in &mut f.blocks {
        for inst in &mut block.insts {
            if inst.op != Op::IntChecked(IntOp::Mul) || sensitive[inst.res as usize] {
                continue;
            }
            let rx = f.values[inst.args[0] as usize].range;
            let ry = f.values[inst.args[1] as usize].range;
            let corners = [
                rx.0 as i64 * ry.0 as i64,
                rx.0 as i64 * ry.1 as i64,
                rx.1 as i64 * ry.0 as i64,
                rx.1 as i64 * ry.1 as i64,
            ];
            let lo = *corners.iter().min().unwrap();
            let hi = *corners.iter().max().unwrap();
            if lo >= i32::MIN as i64 && hi <= i32::MAX as i64 {
                inst.op = Op::Int(IntOp::Mul);
                inst.state = None;
            }
        }
    }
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
