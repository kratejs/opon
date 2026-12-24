//! Decoder for raw LZMA with `lc = 3, lp = 0, pb = 0` and a preset dictionary.
//!
//! It only ever reads data compiled into the program, so malformed input
//! gives wrong output or a panic, never undefined behaviour.

const LITERAL_CONTEXT_BITS: u32 = 3;
const HALF: u16 = 1 << 10;

struct Input<'a> {
    bytes: std::slice::Iter<'a, u8>,
    range: u32,
    code: u32,
}

impl<'a> Input<'a> {
    fn new(data: &'a [u8]) -> Input<'a> {
        let mut input = Input {
            bytes: data.iter(),
            range: u32::MAX,
            code: 0,
        };
        // The first byte is always 0.
        for _ in 0..5 {
            input.code = input.code << 8 | input.byte();
        }
        input
    }

    #[inline(always)]
    fn byte(&mut self) -> u32 {
        self.bytes.next().copied().unwrap_or(0) as u32
    }

    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < 1 << 24 {
            self.range <<= 8;
            self.code = self.code << 8 | self.byte();
        }
    }

    #[inline(always)]
    fn bit(&mut self, probability: &mut u16) -> usize {
        self.normalize();
        let bound = (self.range >> 11) * *probability as u32;
        if self.code < bound {
            self.range = bound;
            *probability += (2048 - *probability) >> 5;
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            *probability -= *probability >> 5;
            1
        }
    }

    fn direct_bits(&mut self, count: u32) -> usize {
        let mut value = 0;
        for _ in 0..count {
            self.normalize();
            self.range >>= 1;
            let bit = self.code >= self.range;
            if bit {
                self.code -= self.range;
            }
            value = value << 1 | bit as usize;
        }
        value
    }

    fn tree(&mut self, probabilities: &mut [u16], bits: u32) -> usize {
        let mut node = 1;
        for _ in 0..bits {
            node = node << 1 | self.bit(&mut probabilities[node]);
        }
        node - (1 << bits)
    }

    /// Lowest bit first. `base` is where node 0 would be.
    fn reverse_tree(&mut self, probabilities: &mut [u16], base: usize, bits: u32) -> usize {
        let (mut node, mut value) = (1, 0);
        for i in 0..bits {
            let bit = self.bit(&mut probabilities[base + node]);
            node = node << 1 | bit;
            value |= bit << i;
        }
        value
    }
}

struct Length {
    choice: [u16; 2],
    low: [u16; 8],
    middle: [u16; 8],
    high: [u16; 256],
}

impl Length {
    fn new() -> Length {
        Length {
            choice: [HALF; 2],
            low: [HALF; 8],
            middle: [HALF; 8],
            high: [HALF; 256],
        }
    }

    fn read(&mut self, input: &mut Input) -> usize {
        if input.bit(&mut self.choice[0]) == 0 {
            2 + input.tree(&mut self.low, 3)
        } else if input.bit(&mut self.choice[1]) == 0 {
            10 + input.tree(&mut self.middle, 3)
        } else {
            18 + input.tree(&mut self.high, 8)
        }
    }
}

/// Unpacks `size` bytes. `preset` is what the compressor had seen before.
pub fn decode(data: &[u8], preset: &[u8], size: usize) -> Vec<u8> {
    let end = preset.len() + size;
    let mut out = Vec::with_capacity(end);
    out.extend_from_slice(preset);
    let mut input = Input::new(data);

    let mut literals = vec![HALF; 0x300 << LITERAL_CONTEXT_BITS];
    let mut is_match = [HALF; 12];
    let mut is_rep = [HALF; 12];
    let mut is_rep0 = [HALF; 12];
    let mut is_rep0_long = [HALF; 12];
    let mut is_rep1 = [HALF; 12];
    let mut is_rep2 = [HALF; 12];
    let mut slots = [[HALF; 64]; 4];
    let mut special = [HALF; 128];
    let mut align = [HALF; 16];
    let (mut match_length, mut rep_length) = (Length::new(), Length::new());
    let mut reps = [0usize; 4];
    let mut state = 0;

    while out.len() < end {
        if input.bit(&mut is_match[state]) == 0 {
            let previous = out.last().copied().unwrap_or(0) as usize;
            let context = previous >> (8 - LITERAL_CONTEXT_BITS);
            let table = &mut literals[0x300 * context..][..0x300];
            let mut symbol = 1;
            if state >= 7 {
                // After a match, the byte that did not match is a good hint.
                let mut hint = out[out.len() - reps[0] - 1] as usize;
                while symbol < 0x100 {
                    let expected = hint >> 7 & 1;
                    hint <<= 1;
                    let bit = input.bit(&mut table[((1 + expected) << 8) + symbol]);
                    symbol = symbol << 1 | bit;
                    if bit != expected {
                        break;
                    }
                }
            }
            while symbol < 0x100 {
                symbol = symbol << 1 | input.bit(&mut table[symbol]);
            }
            out.push(symbol as u8);
            state = match state {
                0..=3 => 0,
                4..=9 => state - 3,
                _ => state - 6,
            };
            continue;
        }
        let length = if input.bit(&mut is_rep[state]) == 0 {
            reps.copy_within(0..3, 1);
            let length = match_length.read(&mut input);
            state = if state < 7 { 7 } else { 10 };
            let slot = input.tree(&mut slots[(length - 2).min(3)], 6);
            reps[0] = if slot < 4 {
                slot
            } else {
                let bits = (slot >> 1) as u32 - 1;
                let base = (2 | slot & 1) << bits;
                base + if slot < 14 {
                    input.reverse_tree(&mut special, base - slot, bits)
                } else {
                    let high = input.direct_bits(bits - 4) << 4;
                    high + input.reverse_tree(&mut align, 0, 4)
                }
            };
            length
        } else {
            if input.bit(&mut is_rep0[state]) == 0 {
                if input.bit(&mut is_rep0_long[state]) == 0 {
                    state = if state < 7 { 9 } else { 11 };
                    out.push(out[out.len() - reps[0] - 1]);
                    continue;
                }
            } else {
                let which = if input.bit(&mut is_rep1[state]) == 0 {
                    1
                } else {
                    2 + input.bit(&mut is_rep2[state])
                };
                reps[..=which].rotate_right(1);
            }
            state = if state < 7 { 8 } else { 11 };
            rep_length.read(&mut input)
        };
        let start = out.len() - reps[0] - 1;
        for i in start..start + length.min(end - out.len()) {
            out.push(out[i]);
        }
    }
    out.drain(..preset.len());
    out
}
