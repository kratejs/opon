//! Vectorised scanning, with a scalar fallback on every target.
//!
//! Three loops cover all searching: the end of a run of one class, two given
//! units at fixed offsets (literals), and a few short sequences of classes
//! ("buckets", after the Teddy algorithm). They are written once over
//! [`Vector`] and instantiated per instruction set.

// Without vectors only the scalar loops remain in use.
#![cfg_attr(
    not(any(target_arch = "x86_64", target_arch = "aarch64")),
    allow(dead_code)
)]

use std::ops::ControlFlow;

use crate::class::Class;

/// A code unit of the input: a Latin-1 character or a UTF-16 unit.
pub trait Unit: Copy + 'static {
    /// Whether units can be surrogates.
    const UTF16: bool;
    fn code(self) -> u32;
    /// The value, or 255 for anything above.
    fn saturate(self) -> u8;
}

impl Unit for u8 {
    const UTF16: bool = false;
    #[inline(always)]
    fn code(self) -> u32 {
        self.into()
    }
    #[inline(always)]
    fn saturate(self) -> u8 {
        self
    }
}

impl Unit for u16 {
    const UTF16: bool = true;
    #[inline(always)]
    fn code(self) -> u32 {
        self.into()
    }
    #[inline(always)]
    fn saturate(self) -> u8 {
        self.min(255) as u8
    }
}

/// A unit `x` with `x | mask == value`, `offset` units into a match.
#[derive(Clone, Copy, Debug)]
pub struct Probe {
    pub offset: u8,
    pub value: u16,
    pub mask: u16,
}

impl Probe {
    #[inline(always)]
    fn accepts<U: Unit>(self, unit: U) -> bool {
        unit.code() | u32::from(self.mask) == u32::from(self.value)
    }
}

/// How many units of each sequence [`Buckets`] looks at, at most.
pub const MAX_BUCKET_LEN: usize = 6;

/// Up to eight sequences of byte sets. A unit `u` may be the `i`th of
/// sequence `k` if bit `k` is set in both `low[i][u & 15]` and
/// `high[i][u >> 4]`; units are saturated to bytes first.
#[derive(Clone, Debug)]
pub struct Buckets {
    pub len: usize,
    pub low: [[u8; 16]; MAX_BUCKET_LEN],
    pub high: [[u8; 16]; MAX_BUCKET_LEN],
}

impl Buckets {
    /// Whether some sequence may start at `at`.
    #[inline(always)]
    pub fn accepts<U: Unit>(&self, s: &[U], at: usize) -> bool {
        let Some(window) = s.get(at..at + self.len) else {
            return false;
        };
        let mut live = 0xFF;
        for ((u, low), high) in window.iter().zip(&self.low).zip(&self.high) {
            let b = u.saturate();
            live &= low[usize::from(b & 15)] & high[usize::from(b >> 4)];
        }
        live != 0
    }
}

/// The operations the scanning loops need. Lanes are bytes.
///
/// Every function is unsafe because it may need an instruction set the caller
/// has to have checked; the loads also need `LANES` readable units.
trait Vector: Copy {
    const LANES: usize;
    unsafe fn load(p: *const u8) -> Self;
    /// Loads UTF-16 units, saturated to bytes.
    unsafe fn load_saturated(p: *const u16) -> Self;
    /// All ones in each lane whose unit `x` has `x | mask == value`.
    unsafe fn probe(p: *const u16, value: u16, mask: u16) -> Self;
    unsafe fn splat(b: u8) -> Self;
    unsafe fn table(t: &[u8; 16]) -> Self;
    /// `self[index & 15]`, or 0 where the index has its top bit set. Other
    /// indexes above 15 must not occur where that matters.
    unsafe fn lookup(self, index: Self) -> Self;
    unsafe fn and(self, other: Self) -> Self;
    unsafe fn or(self, other: Self) -> Self;
    unsafe fn xor(self, other: Self) -> Self;
    unsafe fn eq(self, other: Self) -> Self;
    /// Each lane shifted right by four.
    unsafe fn high_nibble(self) -> Self;
    /// A bit for each lane that is zero.
    unsafe fn zeros(self) -> u32;
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::Vector;
    use std::arch::x86_64::*;

    impl Vector for __m128i {
        const LANES: usize = 16;
        #[inline(always)]
        unsafe fn load(p: *const u8) -> Self {
            unsafe { _mm_loadu_si128(p.cast()) }
        }
        #[inline(always)]
        unsafe fn load_saturated(p: *const u16) -> Self {
            unsafe {
                let max = _mm_set1_epi16(0xFF);
                let a = _mm_min_epu16(_mm_loadu_si128(p.cast()), max);
                let b = _mm_min_epu16(_mm_loadu_si128(p.add(8).cast()), max);
                _mm_packus_epi16(a, b)
            }
        }
        #[inline(always)]
        unsafe fn probe(p: *const u16, value: u16, mask: u16) -> Self {
            unsafe {
                let (value, mask) = (_mm_set1_epi16(value as i16), _mm_set1_epi16(mask as i16));
                let a = _mm_or_si128(_mm_loadu_si128(p.cast()), mask);
                let b = _mm_or_si128(_mm_loadu_si128(p.add(8).cast()), mask);
                _mm_packs_epi16(_mm_cmpeq_epi16(a, value), _mm_cmpeq_epi16(b, value))
            }
        }
        #[inline(always)]
        unsafe fn splat(b: u8) -> Self {
            unsafe { _mm_set1_epi8(b as i8) }
        }
        #[inline(always)]
        unsafe fn table(t: &[u8; 16]) -> Self {
            unsafe { _mm_loadu_si128(t.as_ptr().cast()) }
        }
        #[inline(always)]
        unsafe fn lookup(self, index: Self) -> Self {
            unsafe { _mm_shuffle_epi8(self, index) }
        }
        #[inline(always)]
        unsafe fn and(self, other: Self) -> Self {
            unsafe { _mm_and_si128(self, other) }
        }
        #[inline(always)]
        unsafe fn or(self, other: Self) -> Self {
            unsafe { _mm_or_si128(self, other) }
        }
        #[inline(always)]
        unsafe fn xor(self, other: Self) -> Self {
            unsafe { _mm_xor_si128(self, other) }
        }
        #[inline(always)]
        unsafe fn eq(self, other: Self) -> Self {
            unsafe { _mm_cmpeq_epi8(self, other) }
        }
        #[inline(always)]
        unsafe fn high_nibble(self) -> Self {
            unsafe { _mm_and_si128(_mm_srli_epi16::<4>(self), _mm_set1_epi8(15)) }
        }
        #[inline(always)]
        unsafe fn zeros(self) -> u32 {
            unsafe { _mm_movemask_epi8(_mm_cmpeq_epi8(self, _mm_setzero_si128())) as u32 }
        }
    }

    impl Vector for __m256i {
        const LANES: usize = 32;
        #[inline(always)]
        unsafe fn load(p: *const u8) -> Self {
            unsafe { _mm256_loadu_si256(p.cast()) }
        }
        #[inline(always)]
        unsafe fn load_saturated(p: *const u16) -> Self {
            unsafe {
                let max = _mm256_set1_epi16(0xFF);
                let a = _mm256_min_epu16(_mm256_loadu_si256(p.cast()), max);
                let b = _mm256_min_epu16(_mm256_loadu_si256(p.add(16).cast()), max);
                // Packing works per 128-bit half; put the quarters in order.
                _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi16(a, b))
            }
        }
        #[inline(always)]
        unsafe fn probe(p: *const u16, value: u16, mask: u16) -> Self {
            unsafe {
                let value = _mm256_set1_epi16(value as i16);
                let mask = _mm256_set1_epi16(mask as i16);
                let a = _mm256_or_si256(_mm256_loadu_si256(p.cast()), mask);
                let b = _mm256_or_si256(_mm256_loadu_si256(p.add(16).cast()), mask);
                let (a, b) = (_mm256_cmpeq_epi16(a, value), _mm256_cmpeq_epi16(b, value));
                _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi16(a, b))
            }
        }
        #[inline(always)]
        unsafe fn splat(b: u8) -> Self {
            unsafe { _mm256_set1_epi8(b as i8) }
        }
        #[inline(always)]
        unsafe fn table(t: &[u8; 16]) -> Self {
            unsafe { _mm256_broadcastsi128_si256(_mm_loadu_si128(t.as_ptr().cast())) }
        }
        #[inline(always)]
        unsafe fn lookup(self, index: Self) -> Self {
            unsafe { _mm256_shuffle_epi8(self, index) }
        }
        #[inline(always)]
        unsafe fn and(self, other: Self) -> Self {
            unsafe { _mm256_and_si256(self, other) }
        }
        #[inline(always)]
        unsafe fn or(self, other: Self) -> Self {
            unsafe { _mm256_or_si256(self, other) }
        }
        #[inline(always)]
        unsafe fn xor(self, other: Self) -> Self {
            unsafe { _mm256_xor_si256(self, other) }
        }
        #[inline(always)]
        unsafe fn eq(self, other: Self) -> Self {
            unsafe { _mm256_cmpeq_epi8(self, other) }
        }
        #[inline(always)]
        unsafe fn high_nibble(self) -> Self {
            unsafe { _mm256_and_si256(_mm256_srli_epi16::<4>(self), _mm256_set1_epi8(15)) }
        }
        #[inline(always)]
        unsafe fn zeros(self) -> u32 {
            unsafe { _mm256_movemask_epi8(_mm256_cmpeq_epi8(self, _mm256_setzero_si256())) as u32 }
        }
    }
}

#[cfg(target_arch = "aarch64")]
mod arm {
    use super::Vector;
    use std::arch::aarch64::*;

    impl Vector for uint8x16_t {
        const LANES: usize = 16;
        #[inline(always)]
        unsafe fn load(p: *const u8) -> Self {
            unsafe { vld1q_u8(p) }
        }
        #[inline(always)]
        unsafe fn load_saturated(p: *const u16) -> Self {
            unsafe { vcombine_u8(vqmovn_u16(vld1q_u16(p)), vqmovn_u16(vld1q_u16(p.add(8)))) }
        }
        #[inline(always)]
        unsafe fn probe(p: *const u16, value: u16, mask: u16) -> Self {
            unsafe {
                let (value, mask) = (vdupq_n_u16(value), vdupq_n_u16(mask));
                let a = vceqq_u16(vorrq_u16(vld1q_u16(p), mask), value);
                let b = vceqq_u16(vorrq_u16(vld1q_u16(p.add(8)), mask), value);
                vcombine_u8(vmovn_u16(a), vmovn_u16(b))
            }
        }
        #[inline(always)]
        unsafe fn splat(b: u8) -> Self {
            unsafe { vdupq_n_u8(b) }
        }
        #[inline(always)]
        unsafe fn table(t: &[u8; 16]) -> Self {
            unsafe { vld1q_u8(t.as_ptr()) }
        }
        #[inline(always)]
        unsafe fn lookup(self, index: Self) -> Self {
            // Out of range gives 0, so keep the top bit and the low four.
            unsafe { vqtbl1q_u8(self, vandq_u8(index, vdupq_n_u8(0x8F))) }
        }
        #[inline(always)]
        unsafe fn and(self, other: Self) -> Self {
            unsafe { vandq_u8(self, other) }
        }
        #[inline(always)]
        unsafe fn or(self, other: Self) -> Self {
            unsafe { vorrq_u8(self, other) }
        }
        #[inline(always)]
        unsafe fn xor(self, other: Self) -> Self {
            unsafe { veorq_u8(self, other) }
        }
        #[inline(always)]
        unsafe fn eq(self, other: Self) -> Self {
            unsafe { vceqq_u8(self, other) }
        }
        #[inline(always)]
        unsafe fn high_nibble(self) -> Self {
            unsafe { vshrq_n_u8::<4>(self) }
        }
        #[inline(always)]
        unsafe fn zeros(self) -> u32 {
            const BITS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
            unsafe {
                let bits = vandq_u8(vceqzq_u8(self), vld1q_u8(BITS.as_ptr()));
                let low = vaddv_u8(vget_low_u8(bits));
                let high = vaddv_u8(vget_high_u8(bits));
                u32::from(low) | u32::from(high) << 8
            }
        }
    }
}

/// # Safety
/// `p` must be valid for `V::LANES` units, and `V`'s instructions available.
#[inline(always)]
unsafe fn load<V: Vector, U: Unit>(p: *const U) -> V {
    unsafe {
        if U::UTF16 {
            V::load_saturated(p.cast())
        } else {
            V::load(p.cast())
        }
    }
}

/// # Safety
/// As for [`load`].
#[inline(always)]
unsafe fn probe<V: Vector, U: Unit>(p: *const U, probe: Probe) -> V {
    unsafe {
        if U::UTF16 {
            return V::probe(p.cast(), probe.value, probe.mask);
        }
        V::load(p.cast())
            .or(V::splat(probe.mask as u8))
            .eq(V::splat(probe.value as u8))
    }
}

/// # Safety
/// `V`'s instructions must be available, and `from <= limit <= s.len()`.
#[inline(always)]
unsafe fn run_end_with<V: Vector, U: Unit>(
    class: &Class,
    s: &[U],
    from: usize,
    limit: usize,
) -> usize {
    // SAFETY: the same conditions.
    match unsafe { run_blocks::<V, U>(class, s, from, limit) } {
        ControlFlow::Break(end) => end,
        ControlFlow::Continue(at) => run_end_scalar(class, s, at, limit),
    }
}

/// The end of the run if it lies in the whole vectors from `from`; otherwise
/// the position behind them.
///
/// # Safety
/// `V`'s instructions must be available, and `from <= limit <= s.len()`.
#[inline(always)]
unsafe fn run_blocks<V: Vector, U: Unit>(
    class: &Class,
    s: &[U],
    from: usize,
    limit: usize,
) -> ControlFlow<usize, usize> {
    let mut at = from;
    // SAFETY: `at + LANES <= limit <= s.len()` at every load.
    unsafe {
        let low = V::table(&class.nibbles[0]);
        let high = V::table(&class.nibbles[1]);
        let bit = V::table(&[1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128]);
        let (top, full) = (V::splat(0x80), V::splat(0xFF));
        let exact = !U::UTF16 || class.saturates();
        while at + V::LANES <= limit {
            let x: V = load(s.as_ptr().add(at));
            if !exact && x.eq(full).zeros() != u32::MAX >> (32 - V::LANES) {
                // Units above 255 need the full class.
                let block = &s[at..at + V::LANES];
                match block.iter().position(|u| !class.contains(u.code())) {
                    Some(i) => return ControlFlow::Break(at + i),
                    None => at += V::LANES,
                }
                continue;
            }
            let members = low.lookup(x).or(high.lookup(x.xor(top)));
            let outside = members.and(bit.lookup(x.high_nibble())).zeros();
            if outside != 0 {
                return ControlFlow::Break(at + outside.trailing_zeros() as usize);
            }
            at += V::LANES;
        }
    }
    ControlFlow::Continue(at)
}

fn run_end_scalar<U: Unit>(class: &Class, s: &[U], from: usize, limit: usize) -> usize {
    let run = s[from..limit]
        .iter()
        .position(|u| !class.contains(u.code()));
    run.map_or(limit, |n| from + n)
}

/// # Safety
/// `V`'s instructions must be available.
#[inline(always)]
unsafe fn find_pair_with<V: Vector, U: Unit>(a: Probe, b: Probe, s: &[U], from: usize) -> usize {
    let mut at = from;
    let reach = usize::from(a.offset.max(b.offset));
    // SAFETY: every load ends at or before `at + reach + LANES <= s.len()`.
    unsafe {
        while at + reach + V::LANES <= s.len() {
            let p = s.as_ptr().add(at);
            let x: V = probe(p.add(a.offset.into()), a);
            let y: V = probe(p.add(b.offset.into()), b);
            let hits = !x.and(y).zeros() & (u32::MAX >> (32 - V::LANES));
            if hits != 0 {
                return at + hits.trailing_zeros() as usize;
            }
            at += V::LANES;
        }
    }
    find_pair_scalar(a, b, s, at)
}

fn find_pair_scalar<U: Unit>(a: Probe, b: Probe, s: &[U], from: usize) -> usize {
    let reach = usize::from(a.offset.max(b.offset));
    let hit = |&at: &usize| {
        a.accepts(s[at + usize::from(a.offset)]) && b.accepts(s[at + usize::from(b.offset)])
    };
    (from..s.len().saturating_sub(reach))
        .find(hit)
        .unwrap_or(s.len())
}

/// # Safety
/// `V`'s instructions must be available.
#[inline(always)]
unsafe fn find_buckets_with<V: Vector, U: Unit>(b: &Buckets, s: &[U], from: usize) -> usize {
    let mut at = from;
    // SAFETY: every load ends at or before `at + b.len - 1 + LANES <= s.len()`.
    unsafe {
        let nibble = V::splat(15);
        let mut low = [V::splat(0); MAX_BUCKET_LEN];
        let mut high = low;
        for i in 0..MAX_BUCKET_LEN {
            low[i] = V::table(&b.low[i]);
            high[i] = V::table(&b.high[i]);
        }
        while at + b.len - 1 + V::LANES <= s.len() {
            let mut live = V::splat(0xFF);
            for i in 0..b.len {
                let x: V = load(s.as_ptr().add(at + i));
                let l = low[i].lookup(x.and(nibble));
                live = live.and(l).and(high[i].lookup(x.high_nibble()));
            }
            let hits = !live.zeros() & (u32::MAX >> (32 - V::LANES));
            if hits != 0 {
                return at + hits.trailing_zeros() as usize;
            }
            at += V::LANES;
        }
    }
    find_buckets_scalar(b, s, at)
}

fn find_buckets_scalar<U: Unit>(b: &Buckets, s: &[U], from: usize) -> usize {
    let end = (s.len() + 1).saturating_sub(b.len);
    (from..end).find(|&at| b.accepts(s, at)).unwrap_or(s.len())
}

/// The scanning loops as the matcher uses them. It is compiled once for each
/// implementation, so that the loops become part of it.
pub trait Kernel {
    /// The first index in `from..limit` whose unit is not in `class`, or
    /// `limit`, for a run that is probably short.
    ///
    /// # Safety
    /// The kernel's instructions must be available, and
    /// `from <= limit <= s.len()`.
    unsafe fn run_end<U: Unit>(class: &Class, s: &[U], from: usize, limit: usize) -> usize;
}

/// Works everywhere: a scalar start, then the best loop for the processor.
pub struct Portable;

impl Kernel for Portable {
    #[inline(always)]
    unsafe fn run_end<U: Unit>(class: &Class, s: &[U], from: usize, limit: usize) -> usize {
        const SHORT: usize = 8;
        let soon = limit.min(from + SHORT);
        let end = run_end_scalar(class, s, from, soon);
        if end < soon || soon == limit {
            end
        } else {
            find_run_end(class, s, soon, limit)
        }
    }
}

/// Needs AVX2 and BMI. Classifies the first units with one vector instead of a loop,
/// whose exit a processor could not predict.
#[cfg(target_arch = "x86_64")]
pub struct Avx2;

#[cfg(target_arch = "x86_64")]
impl Kernel for Avx2 {
    #[inline(always)]
    unsafe fn run_end<U: Unit>(class: &Class, s: &[U], from: usize, limit: usize) -> usize {
        use std::arch::x86_64::{__m128i, __m256i};
        let mut at = from;
        // SAFETY: the caller guarantees what these need; `at` only grows
        // while whole vectors fit below `limit`.
        unsafe {
            if limit - at >= 16 {
                match run_blocks::<__m128i, U>(class, s, at, at + 16) {
                    ControlFlow::Break(end) => return end,
                    ControlFlow::Continue(next) => at = next,
                }
                match run_blocks::<__m256i, U>(class, s, at, limit) {
                    ControlFlow::Break(end) => return end,
                    ControlFlow::Continue(next) => at = next,
                }
            }
            run_end_with::<__m128i, U>(class, s, at, limit)
        }
    }
}

/// Defines a function that picks the best instance of a scanning loop.
macro_rules! dispatch {
    ($(#[$doc:meta])* $name:ident, $generic:ident, $scalar:ident,
     ($($arg:ident: $ty:ty),*)) => {
        $(#[$doc])*
        #[inline]
        pub fn $name<U: Unit>($($arg: $ty),*) -> usize {
            #[cfg(target_arch = "x86_64")]
            {
                use std::arch::x86_64::{__m128i, __m256i};
                #[target_feature(enable = "avx2")]
                unsafe fn avx2<U: Unit>($($arg: $ty),*) -> usize {
                    unsafe { $generic::<__m256i, U>($($arg),*) }
                }
                #[target_feature(enable = "sse4.1")]
                unsafe fn sse41<U: Unit>($($arg: $ty),*) -> usize {
                    unsafe { $generic::<__m128i, U>($($arg),*) }
                }
                if is_x86_feature_detected!("avx2") {
                    // SAFETY: the feature was just checked.
                    return unsafe { avx2($($arg),*) };
                }
                if is_x86_feature_detected!("sse4.1") {
                    // SAFETY: the feature was just checked.
                    return unsafe { sse41($($arg),*) };
                }
            }
            #[cfg(target_arch = "aarch64")]
            // SAFETY: NEON is part of the baseline.
            return unsafe { $generic::<std::arch::aarch64::uint8x16_t, U>($($arg),*) };
            #[cfg(not(target_arch = "aarch64"))]
            $scalar($($arg),*)
        }
    };
}

dispatch!(
    /// The first index in `from..limit` whose unit is not in `class`, or `limit`.
    find_run_end, run_end_checked, run_end_scalar,
    (class: &Class, s: &[U], from: usize, limit: usize)
);
dispatch!(
    /// The first index from `from` where both probes accept, or `s.len()`.
    find_pair, find_pair_with, find_pair_scalar,
    (a: Probe, b: Probe, s: &[U], from: usize)
);
dispatch!(
    /// The first index from `from` where a bucket may match, or `s.len()`.
    find_buckets, find_buckets_with, find_buckets_scalar,
    (b: &Buckets, s: &[U], from: usize)
);

/// # Safety
/// `V`'s instructions must be available.
#[inline(always)]
unsafe fn run_end_checked<V: Vector, U: Unit>(
    class: &Class,
    s: &[U],
    from: usize,
    limit: usize,
) -> usize {
    let limit = limit.min(s.len());
    if from >= limit {
        return limit;
    }
    // SAFETY: the bounds were just established.
    unsafe { run_end_with::<V, U>(class, s, from, limit) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::charset::CharSet;

    /// Checks every instance against the scalar loop at all alignments.
    fn check<U: Unit>(s: &[U]) {
        let sets = [
            CharSet::from_ranges(vec![(0x61, 0x7A), (0x30, 0x39)]),
            CharSet::from_ranges(vec![(0x61, 0x61), (0xE9, 0x17F)]),
            CharSet::single(0x20).complement(),
            CharSet::from_ranges(vec![(0, 0xFF)]),
            CharSet::from_ranges(vec![(0, 0xFE)]),
            crate::charset::line_terminators().complement(),
        ];
        let probes = [
            Probe {
                offset: 0,
                value: 0x61,
                mask: 0,
            },
            Probe {
                offset: 3,
                value: 0x62,
                mask: 0x20,
            },
            Probe {
                offset: 5,
                value: 0xE9,
                mask: 0,
            },
        ];
        let mut b = Buckets {
            len: 2,
            low: [[0; 16]; MAX_BUCKET_LEN],
            high: [[0; 16]; MAX_BUCKET_LEN],
        };
        for (i, c) in [(0, 0x61u8), (1, 0x62), (0, 0xFF), (1, 0x20)] {
            b.low[i][usize::from(c & 15)] |= 1 << (c & 1);
            b.high[i][usize::from(c >> 4)] |= 1 << (c & 1);
        }
        for from in 0..=s.len() {
            for set in &sets {
                let class = Class::new(set);
                for limit in [from, (from + 40).min(s.len()), s.len()] {
                    let want = run_end_scalar(&class, s, from, limit);
                    assert_eq!(find_run_end(&class, s, from, limit), want);
                    #[cfg(target_arch = "x86_64")]
                    // SAFETY: SSE4.1 is checked.
                    unsafe {
                        if is_x86_feature_detected!("sse4.1") {
                            type V = std::arch::x86_64::__m128i;
                            assert_eq!(run_end_checked::<V, U>(&class, s, from, limit), want);
                        }
                    }
                }
            }
            for x in probes {
                for y in probes {
                    let want = find_pair_scalar(x, y, s, from);
                    assert_eq!(find_pair(x, y, s, from), want);
                    #[cfg(target_arch = "x86_64")]
                    // SAFETY: SSE4.1 is checked.
                    unsafe {
                        if is_x86_feature_detected!("sse4.1") {
                            type V = std::arch::x86_64::__m128i;
                            assert_eq!(find_pair_with::<V, U>(x, y, s, from), want);
                        }
                    }
                }
            }
            let want = find_buckets_scalar(&b, s, from);
            assert_eq!(find_buckets(&b, s, from), want);
            #[cfg(target_arch = "x86_64")]
            // SAFETY: SSE4.1 is checked.
            unsafe {
                if is_x86_feature_detected!("sse4.1") {
                    type V = std::arch::x86_64::__m128i;
                    assert_eq!(find_buckets_with::<V, U>(&b, s, from), want);
                }
            }
        }
    }

    #[test]
    fn vectors_agree_with_scalars() {
        let mut seed = 1u32;
        for density in [2, 8, 60] {
            let mut next = || {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let r = seed >> 16;
                let pick = [
                    0x62, 0x42, 0x20, 0xE9, 0xFF, 0x100, 0x2028, 0x8000, 0xD800, 0x7F,
                ];
                if r.is_multiple_of(density) {
                    pick[r as usize / 7 % pick.len()]
                } else {
                    0x61u16
                }
            };
            let wide: Vec<u16> = (0..150).map(|_| next()).collect();
            let narrow: Vec<u8> = wide.iter().map(|&u| u as u8).collect();
            check(&wide);
            check(&narrow);
        }
    }
}
