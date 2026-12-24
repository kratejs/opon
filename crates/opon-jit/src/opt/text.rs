//! Parts of strings, whose length is known before they are made.

use super::build::*;
use super::env::Place;
use super::ir::*;
use opon_vm::native;
use opon_vm::string::MAX_LENGTH;

impl Builder<'_> {
    fn has_length(&mut self, string: V, length: V) {
        let place = Place::Fixed(8);
        self.env.facts.learn(string, NO_VALUE, place, length);
    }

    /// `s.slice(from, to)`, where negative places count from the end, or else
    /// `s.substring(from, to)`.
    pub fn part_of(&mut self, s: V, from: V, to: Option<V>, is_slice: bool) -> V {
        let (from, to) = (self.index(from), to.map(|v| self.index(v)));
        let (zero, length) = (self.int(0), self.string_length(s));
        let mut place = |v: V| {
            let mut v = v;
            if self.range(v).0 < 0 {
                if is_slice {
                    let shift = self.int(31);
                    let sign = self.int_op(IntOp::Sar, v, shift);
                    let by = self.int_op(IntOp::And, sign, length);
                    v = self.int_op(IntOp::Add, v, by);
                }
                v = self.extreme(true, v, zero);
            }
            self.extreme(false, v, length)
        };
        let from = place(from);
        let to = to.map_or(length, place);
        let (from, to) = if is_slice || to == length {
            (from, to)
        } else {
            (self.extreme(false, from, to), self.extreme(true, from, to))
        };
        let count = self.int_op(IntOp::Sub, to, from);
        let count = if is_slice && to != length {
            self.extreme(true, count, zero)
        } else {
            count
        };
        let (low, high) = self.range(count);
        self.set_range(count, (low.max(0), high.min(MAX_LENGTH as i32)));
        let leaf = Leaf {
            address: Address::of4(native::substring),
            name: "substring",
            pure: false,
        };
        let args = [s, from, count];
        let v = self.add(Op::PureLeaf(leaf), &args, Repr::Word, Ty::STRING);
        self.has_length(v, count);
        v
    }
}
