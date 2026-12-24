//! Scalar replacement: cells that nothing but this code ever refers to are
//! not allocated. Their fields are values like any other.
//!
//! A cell qualifies if it is only written, read at fixed places, and mentioned
//! by states. For those, the fields at that point are listed in the state, and
//! leaving there makes the cell after all (see `exit`).

use super::ir::*;
use std::collections::BTreeMap;

/// What is in a cell at some point, by offset.
type Fields = BTreeMap<i32, V>;

/// The cell an address is in, and how far.
type Roots = HashMap<V, (V, i32)>;

/// Offset under which `StoreImm32(0, ..)`, a change of shape, is kept.
const SHAPE: i32 = 0;

pub fn replace(f: &mut Func) {
    let order = f.rpo();
    let mut allocs: Vec<(V, B, u32, u64)> = Vec::new();
    let mut roots: Roots = HashMap::default();
    // Fields that hold an address inside their own cell, as those of arrays
    // with their elements do: what is read from there is one, too.
    let mut inner: HashMap<(V, i32), (V, i32)> = HashMap::default();
    let mut changing: Vec<V> = Vec::new();
    for &b in &order {
        for inst in &f.blocks[b as usize].insts {
            match inst.op {
                Op::Alloc { size, header } => {
                    allocs.push((inst.res, b, size, header));
                    roots.insert(inst.res, (inst.res, 0));
                }
                Op::AddRaw(by) => {
                    if let Some(&(root, at)) = roots.get(&inst.args[0]) {
                        roots.insert(inst.res, (root, at + by));
                    }
                }
                Op::Refine => {
                    if let Some(&root) = roots.get(&inst.args[0]) {
                        roots.insert(inst.res, root);
                    }
                }
                Op::Store(Width::B8, disp) => {
                    if let Some(&(root, at)) = roots.get(&inst.args[0]) {
                        let own = roots.get(&inst.args[1]).filter(|r| r.0 == root);
                        let field = (root, at + disp);
                        match inner.get(&field) {
                            None => {
                                own.map(|&own| inner.insert(field, own));
                            }
                            Some(before) if own == Some(before) => {}
                            // Too much to follow.
                            Some(_) => changing.push(root),
                        }
                    }
                }
                Op::Load(Width::B8, disp) => {
                    let inside = roots
                        .get(&inst.args[0])
                        .and_then(|&(root, at)| inner.get(&(root, at + disp)));
                    if let Some(&inside) = inside {
                        roots.insert(inst.res, inside);
                    }
                }
                _ => {}
            }
        }
    }
    if allocs.is_empty() {
        return;
    }
    let homes: HashMap<V, B> = allocs.iter().map(|a| (a.0, a.1)).collect();
    let loops = loops(f, &order);
    let mut escapes: HashMap<V, bool> = allocs
        .iter()
        .map(|a| (a.0, changing.contains(&a.0)))
        .collect();
    // Cells stored in other cells: they escape together.
    let mut inside: Vec<(V, V)> = Vec::new();
    for &b in &order {
        let block = &f.blocks[b as usize];
        for inst in &block.insts {
            let base = inst.args.first().and_then(|a| roots.get(a));
            let fixed = match inst.op {
                Op::Store(Width::B8, _) | Op::StoreImm32(0, _) => {
                    // Fields that change in a loop would need phis there.
                    base.is_some_and(|r| {
                        let home = homes[&r.0] as usize;
                        loops.iter().all(|l| !l[b as usize] || l[home])
                    })
                }
                Op::Load(Width::B8, _) | Op::AddRaw(_) | Op::Refine => base.is_some(),
                Op::LoadIndexed(Width::B8, ..) => {
                    base.is_some() && constant(f, &order, inst.args[1]).is_some()
                }
                _ => false,
            };
            for (i, a) in inst.args.iter().enumerate() {
                let Some(&(root, _)) = roots.get(a) else {
                    continue;
                };
                if fixed && i == 0 {
                    continue;
                }
                match (&inst.op, base) {
                    (Op::Store(Width::B8, _), Some(&(into, _))) if fixed && i == 1 => {
                        // An array's pointer to the elements inside it is fine.
                        if into != root {
                            inside.push((root, into));
                        }
                    }
                    _ => {
                        escapes.insert(root, true);
                    }
                }
            }
        }
    }
    loop {
        let mut changed = false;
        for (cell, into) in &inside {
            if escapes[into] && !escapes[cell] {
                escapes.insert(*cell, true);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // Containers first, so that states know which cells inside them they need.
    let mut left: Vec<_> = allocs.into_iter().filter(|a| !escapes[&a.0]).collect();
    while !left.is_empty() {
        let free = left.iter().position(|a| {
            !inside
                .iter()
                .any(|(cell, into)| *cell == a.0 && left.iter().any(|b| b.0 == *into))
        });
        // Cells that contain each other stay.
        let Some(i) = free else { break };
        let alloc = left.remove(i);
        let done = replace_one(f, &order, &roots, alloc);
        if done == Replaced::AndUncovered {
            // What was read from it has turned out to be another cell. All that
            // is done with that has a new name now, and nobody has looked at it.
            return replace(f);
        }
        if done == Replaced::No {
            // What is inside a cell that stays has to stay as well.
            let mut gone = vec![alloc.0];
            while let Some(kept) = gone.pop() {
                for (cell, into) in &inside {
                    if *into == kept && left.iter().any(|a| a.0 == *cell) {
                        left.retain(|a| a.0 != *cell);
                        gone.push(*cell);
                    }
                }
            }
        }
    }
}

/// The blocks of each loop. `Block::loop_depth` does not tell: the code after a
/// loop can have that of the loop.
fn loops(f: &Func, order: &[B]) -> Vec<Vec<bool>> {
    let mut rank = vec![usize::MAX; f.blocks.len()];
    order
        .iter()
        .enumerate()
        .for_each(|(i, &b)| rank[b as usize] = i);
    let mut loops = Vec::new();
    for (i, &header) in order.iter().enumerate() {
        let preds = &f.blocks[header as usize].preds;
        let back = |&&p: &&B| rank[p as usize] != usize::MAX && rank[p as usize] >= i;
        let mut work: Vec<B> = preds.iter().filter(back).copied().collect();
        if work.is_empty() {
            continue;
        }
        let mut body = vec![false; f.blocks.len()];
        body[header as usize] = true;
        while let Some(b) = work.pop() {
            if !std::mem::replace(&mut body[b as usize], true) {
                work.extend(&f.blocks[b as usize].preds);
            }
        }
        loops.push(body);
    }
    loops
}

fn constant(f: &Func, order: &[B], v: V) -> Option<u64> {
    let first = &f.blocks[order[0] as usize].insts;
    first.iter().find(|i| i.res == v).and_then(|i| match i.op {
        Op::Const(bits) => Some(bits),
        _ => None,
    })
}

/// What is in a cell after coming one of several ways. `None` if some field
/// would need what cannot be had here: the cell is of no use from there on.
fn join(
    f: &mut Func,
    ways: &[Fields],
    complete: bool,
    roots: &Roots,
    phi: &mut dyn FnMut(V, Vec<V>),
) -> Option<Fields> {
    let mut joined = Fields::new();
    if ways.iter().any(|w| !w.keys().eq(ways[0].keys())) {
        return None;
    }
    for (&at, &v) in &ways[0] {
        let args: Vec<V> = ways.iter().map(|w| w[&at]).collect();
        if args.iter().all(|&a| a == v) {
            joined.insert(at, v);
            continue;
        }
        let words = args
            .iter()
            .all(|a| f.repr(*a) == Repr::Word && !roots.contains_key(a));
        if !complete || !words {
            return None;
        }
        let ty = args.iter().fold(Ty::NONE, |ty, &a| ty.or(f.ty(a)));
        let value = f.value(Repr::Word, ty);
        phi(value, args);
        joined.insert(at, value);
    }
    Some(joined)
}

#[derive(PartialEq, Eq)]
enum Replaced {
    /// With nothing changed.
    No,
    Yes,
    /// And another cell was read from it.
    AndUncovered,
}

/// Replaces one cell, unless a read finds a field that has no value yet.
fn replace_one(f: &mut Func, order: &[B], roots: &Roots, alloc: (V, B, u32, u64)) -> Replaced {
    let (cell, home, size, header) = alloc;
    let is_cell = |v: &V| roots.get(v).filter(|r| r.0 == cell).map(|r| r.1);
    let mut out: HashMap<B, Fields> = HashMap::default();
    let mut loads: Vec<(V, V)> = Vec::new();
    let mut fields_of: Vec<(S, Fields)> = Vec::new();
    // Phis for fields that differ between the ways into a block.
    let mut phis: Vec<(B, V, Vec<V>)> = Vec::new();
    let mark = f.values.len();
    let mut shape_ids: Vec<(V, u32)> = Vec::new();
    let mut fine = true;
    let rank: HashMap<B, usize> = order.iter().enumerate().map(|(i, &b)| (b, i)).collect();
    for (i, &b) in order.iter().enumerate() {
        let mut fields: Option<Fields> = None;
        let preds = f.blocks[b as usize].preds.clone();
        if b != home && !preds.is_empty() {
            // A way back into a loop changes nothing: stores in loops were
            // ruled out.
            let ways: Vec<_> = preds
                .iter()
                .filter(|p| rank[p] < i)
                .map(|p| (*p, out.get(p).cloned()))
                .collect();
            if !ways.is_empty() && ways.iter().all(|w| w.1.is_some()) {
                let ways: Vec<Fields> = ways.into_iter().map(|w| w.1.unwrap()).collect();
                fields = join(
                    f,
                    &ways,
                    ways.len() == preds.len(),
                    roots,
                    &mut |phi, args| {
                        phis.push((b, phi, args));
                    },
                );
            }
        }
        if fields.is_none() && b != home {
            // Nothing here can mention the cell: it is not made on all ways.
            let insts = &f.blocks[b as usize].insts;
            fine &= !insts
                .iter()
                .any(|i| i.args.first().is_some_and(|a| is_cell(a).is_some()));
        }
        // Taken out for as long as values are added to the function.
        let insts = std::mem::take(&mut f.blocks[b as usize].insts);
        for inst in &insts {
            if inst.res == cell {
                fields = Some(Fields::new());
                continue;
            }
            if let Some(s) = inst.state {
                let state = &f.states[s as usize];
                let mentioned = state.regs.iter().any(|r| is_cell(&r.1).is_some())
                    || state.fields.iter().any(|x| is_cell(&x.2).is_some());
                if mentioned {
                    let Some(fields) = &fields else {
                        fine = false;
                        continue;
                    };
                    if !fields_of.iter().any(|x| x.0 == s) {
                        fields_of.push((s, fields.clone()));
                    }
                }
            }
            let Some(at) = inst.args.first().and_then(is_cell) else {
                continue;
            };
            let Some(fields) = &mut fields else {
                fine = false;
                continue;
            };
            match inst.op {
                Op::Store(_, disp) => {
                    fields.insert(at + disp, inst.args[1]);
                }
                Op::StoreImm32(_, id) => {
                    let v = f.value(Repr::Raw, Ty::NONE);
                    shape_ids.push((v, id));
                    fields.insert(SHAPE, v);
                }
                Op::Load(_, disp) => match fields.get(&(at + disp)) {
                    Some(&v) => loads.push((inst.res, v)),
                    None => fine = false,
                },
                Op::LoadIndexed(_, scale, disp) => {
                    let index = constant(f, order, inst.args[1]).expect("checked before") as i32;
                    match fields.get(&(at + disp + index * scale as i32)) {
                        Some(&v) => loads.push((inst.res, v)),
                        None => fine = false,
                    }
                }
                _ => {}
            }
        }
        f.blocks[b as usize].insts = insts;
        if let Some(fields) = fields {
            out.insert(b, fields);
        }
    }
    if !fine {
        f.values.truncate(mark);
        return Replaced::No;
    }
    let uncovers = loads
        .iter()
        .any(|(_, to)| roots.get(to).is_some_and(|r| r.0 != cell));
    f.virtuals.insert(cell, Virtual { size, header });
    for (s, fields) in fields_of {
        let state = &mut f.states[s as usize];
        state
            .fields
            .extend(fields.into_iter().map(|(at, v)| (cell, at, v)));
    }
    for (b, phi, args) in phis {
        let inst = Inst {
            op: Op::Phi,
            args: args.into(),
            res: phi,
            state: None,
        };
        f.blocks[b as usize].insts.insert(0, inst);
    }
    for (v, id) in shape_ids {
        let inst = Inst {
            op: Op::Const(id as u64),
            args: Args::NONE,
            res: v,
            state: None,
        };
        f.blocks[order[0] as usize].insts.insert(0, inst);
    }
    // Reads become the values; the cell's own instructions go.
    let mut by: Vec<V> = (0..f.values.len() as V).collect();
    loads.iter().for_each(|&(from, to)| by[from as usize] = to);
    for block in &mut f.blocks {
        block.insts.retain(|inst| {
            inst.res != cell && !inst.args.first().is_some_and(|a| is_cell(a).is_some())
        });
    }
    // Other names of the cell itself.
    for (&name, &(root, at)) in roots {
        if root == cell && at == 0 {
            by[name as usize] = cell;
        } else if root == cell {
            f.inner.insert(name, (cell, at));
        }
    }
    super::pass::substitute(f, &mut by);
    if uncovers {
        Replaced::AndUncovered
    } else {
        Replaced::Yes
    }
}
