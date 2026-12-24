//! Which units of a vector are in a set.

use super::machine::{Alu, Asm, Mem, Operand, RDX};
use super::set::{High, Set, complement};

/// How units are laid out for the test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lanes {
    /// Latin-1.
    Bytes,
    /// UTF-16, each unit in its own 16 bits.
    Words,
    /// UTF-16 made bytes, with 255 for everything above.
    Saturated,
}

/// A comparison with one range.
#[derive(Clone, Copy, Debug)]
enum Test {
    Equal(u8),
    /// At most.
    Most(u8),
    /// At least.
    Least(u8),
    /// The unit minus the first is at most the second.
    Within(u8, u8),
}

#[derive(Clone, Debug)]
enum Kind {
    /// In one of the ranges, or in none of them if `outside`.
    Ranges { tests: Vec<Test>, outside: bool },
    /// By nibbles, see `opon_regexp::native::Class`; `high` for bytes above 127.
    Nibbles { high: bool },
}

/// How to test a set, with the constants for it (each once, 16 bytes).
#[derive(Clone, Debug)]
pub struct Classifier {
    pub lanes: Lanes,
    pub constants: Vec<[u8; 16]>,
    kind: Kind,
    /// Otherwise a unit above 254 counts as outside, and has to be looked at.
    pub exact: bool,
}

/// Where the constants are.
#[derive(Clone, Copy)]
pub enum Constants {
    /// Behind the code. The function gives the operand's patch position away.
    Code,
    /// In registers from this one on.
    Registers(u8),
}

const MAX_RANGES: usize = 3;
const LOW: u8 = 0;
const BIT: u8 = 1;
const FIFTEEN: u8 = 2;
const HIGH: u8 = 3;
const TOP: u8 = 4;

impl Classifier {
    pub fn new(set: &Set, wide: bool) -> Classifier {
        let max = if wide { 0xFFFF } else { 0xFF };
        if let Some(ranges) = set.ranges(wide) {
            let gaps = complement(&ranges, max);
            let outside = gaps.len() < ranges.len();
            let few = if outside { gaps } else { ranges };
            if few.len() <= MAX_RANGES {
                return Self::of_ranges(&few, outside, wide);
            }
        }
        let mut bytes = set.bytes;
        let mut exact = true;
        if wide {
            let last = bytes.contains(255);
            exact = match set.high {
                High::None => !last,
                High::All => last,
                _ => false,
            };
            if !exact {
                bytes.0[3] &= !(1 << 63);
            }
        }
        let mut nibbles = [[0u8; 16]; 2];
        for b in bytes.iter() {
            nibbles[usize::from(b >> 7)][usize::from(b & 15)] |= 1 << (b >> 4 & 7);
        }
        let bits = [1, 2, 4, 8, 16, 32, 64, 128];
        // Indexes above 7 only come with bytes above 127, which the first table
        // answers with 0.
        let bit = std::array::from_fn(|i| bits[i % 8]);
        let high = nibbles[1] != [0; 16];
        let mut constants = vec![nibbles[0], bit, [15; 16]];
        if high {
            constants.extend([nibbles[1], [0x80; 16]]);
        }
        if wide {
            constants.push(words(0xFF));
        }
        Classifier {
            lanes: if wide { Lanes::Saturated } else { Lanes::Bytes },
            constants,
            kind: Kind::Nibbles { high },
            exact,
        }
    }

    fn of_ranges(ranges: &[(u16, u16)], outside: bool, wide: bool) -> Classifier {
        let max = if wide { 0xFFFF } else { 0xFF };
        let mut constants = Vec::new();
        let mut constant = |value: u16| {
            constants.push(if wide {
                words(value)
            } else {
                [value as u8; 16]
            });
            constants.len() as u8 - 1
        };
        let tests = ranges
            .iter()
            .map(|&(a, b)| {
                if a == b {
                    Test::Equal(constant(a))
                } else if a == 0 {
                    Test::Most(constant(b))
                } else if b == max {
                    Test::Least(constant(a))
                } else {
                    Test::Within(constant(a), constant(b - a))
                }
            })
            .collect();
        Classifier {
            lanes: if wide { Lanes::Words } else { Lanes::Bytes },
            constants,
            kind: Kind::Ranges { tests, outside },
            exact: true,
        }
    }

    /// Units in 16 bytes of lanes.
    pub fn units(&self) -> i32 {
        if self.lanes == Lanes::Words { 8 } else { 16 }
    }

    /// Bytes to read for 16 bytes of lanes.
    pub fn bytes(&self) -> i32 {
        if self.lanes == Lanes::Saturated {
            32
        } else {
            16
        }
    }

    /// Writes code that sets a bit in `edx` for each lane byte that is *not* in
    /// the set. Reads from `at`; uses the vector registers `free` to `free + 3`.
    /// `long` for 32 bytes of lanes. `patch` gets the constants to fill in.
    pub fn emit(
        &self,
        a: &mut Asm,
        at: Mem,
        long: bool,
        free: u8,
        from: Constants,
        patch: &mut Vec<(usize, [u8; 16])>,
    ) {
        let (x, t, u, all) = (free, free + 1, free + 2, free + 3);
        let mut with = |a: &mut Asm, map, op, dst, src, constant: u8| match from {
            Constants::Registers(first) => {
                a.vex(
                    map,
                    1,
                    false,
                    long,
                    op,
                    dst,
                    src,
                    Operand::Reg(first + constant),
                );
            }
            Constants::Code => {
                let at = a.vex(map, 1, false, long, op, dst, src, Operand::Code);
                patch.push((at, self.constants[usize::from(constant)]));
            }
        };
        let reg = |a: &mut Asm, map, op, dst, src, last| {
            a.vex(map, 1, false, long, op, dst, src, Operand::Reg(last));
        };
        let load = |a: &mut Asm, dst, at| {
            a.vex(1, 2, false, long, 0x6F, dst, 0, Operand::Mem(at));
        };
        load(a, x, at);
        if self.lanes == Lanes::Saturated {
            let step = if long { 32 } else { 16 };
            load(
                a,
                t,
                Mem {
                    disp: at.disp + step,
                    ..at
                },
            );
            let limit = self.constants.len() as u8 - 1;
            with(a, 2, 0x3A, x, x, limit);
            with(a, 2, 0x3A, t, t, limit);
            reg(a, 1, 0x67, x, x, t);
            if long {
                // Packing works on halves.
                a.quarters_in_order(x);
            }
        }
        let word = self.lanes == Lanes::Words;
        let equal = if word { 0x75 } else { 0x74 };
        let mut inverse = false;
        match &self.kind {
            Kind::Ranges { tests, outside } => {
                let (min_map, min) = if word { (2, 0x3A) } else { (1, 0xDA) };
                let (max_map, max) = if word { (2, 0x3E) } else { (1, 0xDE) };
                let sub = if word { 0xF9 } else { 0xF8 };
                for (i, &test) in tests.iter().enumerate() {
                    let to = if i == 0 { all } else { t };
                    match test {
                        Test::Equal(c) => with(a, 1, equal, to, x, c),
                        Test::Most(c) => {
                            with(a, min_map, min, to, x, c);
                            reg(a, 1, equal, to, to, x);
                        }
                        Test::Least(c) => {
                            with(a, max_map, max, to, x, c);
                            reg(a, 1, equal, to, to, x);
                        }
                        Test::Within(from, span) => {
                            with(a, 1, sub, to, x, from);
                            with(a, min_map, min, u, to, span);
                            reg(a, 1, equal, to, to, u);
                        }
                    }
                    if i > 0 {
                        reg(a, 1, 0xEB, all, all, t);
                    }
                }
                if tests.is_empty() {
                    reg(a, 1, 0xEF, all, all, all);
                }
                inverse = !outside;
            }
            Kind::Nibbles { high } => {
                // The shuffle takes the table first, so it has to be in a
                // register: load it with an `or` of nothing.
                let mut table = |a: &mut Asm, dst, constant: u8| match from {
                    Constants::Registers(first) => {
                        a.vex(
                            1,
                            2,
                            false,
                            long,
                            0x6F,
                            dst,
                            0,
                            Operand::Reg(first + constant),
                        );
                    }
                    Constants::Code => {
                        let at = a.vex(1, 2, false, long, 0x6F, dst, 0, Operand::Code);
                        patch.push((at, self.constants[usize::from(constant)]));
                    }
                };
                table(a, all, LOW);
                table(a, u, BIT);
                reg(a, 2, 0x00, all, all, x);
                if *high {
                    table(a, t, HIGH);
                }
                let mut shifted = t;
                if *high {
                    // One register more.
                    shifted = free + 4;
                }
                a.words_down_4(shifted, x, long);
                match from {
                    Constants::Registers(first) => {
                        reg(a, 1, 0xDB, shifted, shifted, first + FIFTEEN);
                    }
                    Constants::Code => {
                        let at = a.vex(1, 1, false, long, 0xDB, shifted, shifted, Operand::Code);
                        patch.push((at, self.constants[usize::from(FIFTEEN)]));
                    }
                }
                reg(a, 2, 0x00, u, u, shifted);
                if *high {
                    match from {
                        Constants::Registers(first) => reg(a, 1, 0xEF, x, x, first + TOP),
                        Constants::Code => {
                            let at = a.vex(1, 1, false, long, 0xEF, x, x, Operand::Code);
                            patch.push((at, self.constants[usize::from(TOP)]));
                        }
                    }
                    reg(a, 2, 0x00, t, t, x);
                    reg(a, 1, 0xEB, all, all, t);
                }
                reg(a, 1, 0xDB, all, all, u);
                reg(a, 1, 0xEF, u, u, u);
                reg(a, 1, 0x74, all, all, u);
            }
        }
        // vpmovmskb edx, all
        a.vex(1, 1, false, long, 0xD7, RDX, 0, Operand::Reg(all));
        if inverse {
            a.alu_imm(Alu::Xor, false, RDX, if long { -1 } else { 0xFFFF });
        }
    }
}

/// A word eight times.
pub fn words(value: u16) -> [u8; 16] {
    std::array::from_fn(|i| value.to_le_bytes()[i % 2])
}
