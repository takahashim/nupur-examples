//! Finding the first byte of a set in a slice, sixteen bytes at a time: the
//! generator's scan for the bytes to escape (`escape`), and the parsers'
//! for the end of a string (`parse`, `tape`).
//!
//! Ruby-free. The vector paths are the baseline of their
//! target - NEON on aarch64, SSE2 on x86_64, both always present there - so
//! nothing is detected at run time; elsewhere a block is read a byte at a
//! time. The one `unsafe` per path is the load of a 16-byte array; the
//! tests hold the scan to the scalar definition, byte for byte, over random
//! input.
//!
//! And the other end of the same trade: a block of a fixed width stored
//! into a `Vec`'s spare room ([`put_block`]), the one other `unsafe` here.

#![allow(unsafe_code)]

/// The first `keep` bytes of `block` appended to `out`, by a store of all
/// `N` into its spare room: `false`, and nothing stored, when `out` has
/// not `N` bytes of room, or `keep` is past `N`.
///
/// A writer of short texts stores a whole block and keeps the text's
/// length of it: a store of a width the compiler knows is a few
/// instructions, where one of the text's length is a call to `memmove`.
/// `Vec::extend_from_slice` then `truncate` say the same, but are that few
/// instructions only while the compiler inlines them - which it does not
/// in a build of one codegen unit, where a JSON writer ran half again as
/// long.
#[inline(always)]
pub fn put_block<const N: usize>(out: &mut Vec<u8>, block: &[u8; N], keep: usize) -> bool {
    let len = out.len();
    if out.capacity() - len < N || keep > N {
        return false;
    }
    // SAFETY: `out` has `N` bytes of room past `len` (above), in its own
    // allocation, which `block` - borrowed apart from `out` - is no part
    // of. The new length is at most `len + N`, within the capacity, and
    // every byte below it is written: `out`'s own, then `block`'s.
    unsafe {
        core::ptr::copy_nonoverlapping(block.as_ptr(), out.as_mut_ptr().add(len), N);
        out.set_len(len + keep);
    }
    true
}

/// The `keep` bytes of `out` from `from`, appended to it again, by a copy
/// of 32 within it: `false`, and nothing appended, when `out` does not
/// hold 32 bytes from `from`, has not 32 of room, or `keep` is past 32.
///
/// For a text written before and wanted again - a key, in a JSON writer:
/// straight from where it is to the end, with no buffer between, which
/// [`put_block`] would be handed.
#[inline(always)]
pub fn put_again(out: &mut Vec<u8>, from: usize, keep: usize) -> bool {
    let len = out.len();
    if keep > 32 || from.checked_add(32).is_none_or(|end| end > len) || out.capacity() - len < 32 {
        return false;
    }
    // SAFETY: the 32 bytes from `from` are below `len`, so written; the 32
    // from `len` are within the capacity (above), and past the first 32,
    // so the two do not overlap. The new length is at most `len + 32`, and
    // every byte below it is written: `out`'s own, then the copy.
    unsafe {
        let base = out.as_mut_ptr();
        core::ptr::copy_nonoverlapping(base.add(from), base.add(len), 32);
        out.set_len(len + keep);
    }
    true
}

/// A set of bytes: every byte below `below`, the bytes of `eq`, and - with
/// `high` - every byte from 0x80 up.
#[derive(Clone, Copy, Debug)]
pub struct ByteSet {
    below: u8,
    eq: [u8; 4],
    n_eq: usize,
    high: bool,
    /// Every byte's membership, one load a byte: the scan of a target with
    /// no vector path, and the tests'.
    #[cfg_attr(
        any(target_arch = "aarch64", target_arch = "x86_64"),
        allow(dead_code, reason = "read by the scan of other targets, and by tests")
    )]
    table: [bool; 256],
}

impl ByteSet {
    /// The bytes below `below` (0 for none), the bytes of `eq` (at most
    /// four; more is a mistake caught here), and every byte past ASCII when
    /// `high`.
    pub const fn new(below: u8, eq: &[u8], high: bool) -> ByteSet {
        assert!(eq.len() <= 4, "a ByteSet takes at most four bytes to match");
        let mut e = [0u8; 4];
        let mut i = 0;
        while i < eq.len() {
            e[i] = eq[i];
            i += 1;
        }
        /* The unused slots repeat the first byte (or a byte `below`
         * already holds), so a vector compare against them adds nothing. */
        while i < 4 {
            e[i] = if eq.is_empty() { 0 } else { eq[0] };
            i += 1;
        }
        let mut table = [false; 256];
        let mut b = 0;
        while b < 256 {
            /* `b` < 256, so the byte is exact; a `const fn` has no `TryFrom`. */
            #[allow(clippy::cast_possible_truncation, reason = "b < 256, the loop's bound")]
            #[cfg_attr(
                dylint_lib = "nupur_lints",
                allow(
                    c_integer_outside_int,
                    reason = "a byte index below 256, in a const fn, which has no TryFrom"
                )
            )]
            let c = b as u8;
            let mut hit = c < below || (high && c >= 0x80);
            let mut k = 0;
            while k < eq.len() {
                hit = hit || eq[k] == c;
                k += 1;
            }
            table[b] = hit;
            b += 1;
        }
        ByteSet {
            below,
            eq: e,
            n_eq: eq.len(),
            high,
            table,
        }
    }

    /// Whether `b` is in the set.
    #[inline(always)]
    #[cfg_attr(
        any(target_arch = "aarch64", target_arch = "x86_64"),
        allow(dead_code, reason = "the scan of other targets, and tests")
    )]
    pub fn contains(&self, b: u8) -> bool {
        self.table[usize::from(b)]
    }
}

/// The first index from `from` whose byte is in `set`, or `s.len()` when
/// none is (and `from` past the end answers `s.len()`).
///
/// Sixteen bytes at a time, the tail too: the last sixteen bytes of `s`
/// read again with the lanes already passed masked off, or - when all of
/// `s` is shorter - its bytes in a block of their own. A short string, the
/// common one, is one block and no loop a byte.
#[inline(always)]
pub fn find(s: &[u8], from: usize, set: &ByteSet) -> usize {
    let len = s.len();
    let mut i = from.min(len);
    let probe = Probe::new(set);
    while let Some(block) = s.get(i..i + 16).and_then(|b| <&[u8; 16]>::try_from(b).ok()) {
        let m = probe.mask(block);
        if m != 0 {
            return i + first_lane(m);
        }
        i += 16;
    }
    if i == len {
        return len;
    }
    if let Some(off) = len.checked_sub(16) {
        let Some(block) = s.get(off..).and_then(|b| <&[u8; 16]>::try_from(b).ok()) else {
            return len;
        };
        let m = probe.mask(block) & lanes_from(i - off);
        return if m != 0 { off + first_lane(m) } else { len };
    }
    let rest = s.get(i..).unwrap_or_default();
    let m = probe.mask(&padded(rest)) & lanes_below(rest.len());
    if m != 0 {
        i + first_lane(m)
    } else {
        len
    }
}

/// `b` (shorter than sixteen bytes) in a block, the lanes past it zero: put
/// together in registers, from loads that may overlap. A block filled by
/// small stores and then loaded whole waits for the stores to land, which
/// cost a short string more than its scan.
#[inline(always)]
fn padded(b: &[u8]) -> [u8; 16] {
    let n = b.len();
    let v: u128 = if let (Some(lo), Some(hi)) = (b.first_chunk::<8>(), b.last_chunk::<8>()) {
        u128::from(u64::from_le_bytes(*lo))
            | u128::from(u64::from_le_bytes(*hi))
                .checked_shl(lane_bits8(n.saturating_sub(8)))
                .unwrap_or(0)
    } else if let (Some(lo), Some(hi)) = (b.first_chunk::<4>(), b.last_chunk::<4>()) {
        u128::from(
            u64::from(u32::from_le_bytes(*lo))
                | (u64::from(u32::from_le_bytes(*hi)) << lane_bits8(n - 4)),
        )
    } else if let (Some(&first), Some(&mid), Some(&last)) = (b.first(), b.get(n / 2), b.last()) {
        u128::from(
            u32::from(first)
                | (u32::from(mid) << lane_bits8(n / 2))
                | (u32::from(last) << lane_bits8(n - 1)),
        )
    } else {
        0
    };
    v.to_le_bytes()
}

/// The bits `k` bytes take.
#[inline(always)]
fn lane_bits8(k: usize) -> u32 {
    u32::try_from(k * 8).unwrap_or(u32::MAX)
}

/// `s` as a block, zero past its bytes, when it is shorter than sixteen
/// bytes and none of them is in `set`: a short string with nothing to
/// escape, for a writer that puts it out as the block it is.
#[inline(always)]
pub fn plain_block(s: &[u8], set: &ByteSet) -> Option<[u8; 16]> {
    if s.len() >= 16 {
        return None;
    }
    let block = padded(s);
    (Probe::new(set).mask(&block) & lanes_below(s.len()) == 0).then_some(block)
}

/// The lanes from `k` on, and the first `n`, of a block's mask (`k`, `n`
/// below 16).
#[inline(always)]
fn lanes_from(k: usize) -> u64 {
    u64::MAX.checked_shl(lane_shift(k)).unwrap_or(0)
}

#[inline(always)]
fn lanes_below(n: usize) -> u64 {
    !lanes_from(n)
}

#[inline(always)]
fn lane_shift(k: usize) -> u32 {
    u32::try_from(k * LANE_BITS).unwrap_or(u32::MAX)
}

/// The first lane set in a block's mask, which is not 0.
#[inline(always)]
fn first_lane(m: u64) -> usize {
    usize::try_from(m.trailing_zeros()).unwrap_or(0) / LANE_BITS
}

/// The bits of a block's mask a lane takes.
#[cfg(target_arch = "aarch64")]
const LANE_BITS: usize = 4;
#[cfg(not(target_arch = "aarch64"))]
const LANE_BITS: usize = 1;

/// A set's bytes broadcast into vectors, once a scan, and the test of a
/// block against them: lane `k` of the mask the bits from `k * LANE_BITS`,
/// all set when the byte is in the set.
#[cfg(target_arch = "aarch64")]
struct Probe {
    below: core::arch::aarch64::uint8x16_t,
    eq: [core::arch::aarch64::uint8x16_t; 4],
    any_eq: bool,
    high: bool,
}

#[cfg(target_arch = "aarch64")]
impl Probe {
    #[inline(always)]
    fn new(set: &ByteSet) -> Probe {
        use core::arch::aarch64::*;
        // SAFETY: NEON is part of every aarch64 target Rust supports; these
        // broadcast a byte into a register.
        unsafe {
            Probe {
                below: vdupq_n_u8(set.below),
                eq: [
                    vdupq_n_u8(set.eq[0]),
                    vdupq_n_u8(set.eq[1]),
                    vdupq_n_u8(set.eq[2]),
                    vdupq_n_u8(set.eq[3]),
                ],
                any_eq: set.n_eq > 0,
                high: set.high,
            }
        }
    }

    #[inline(always)]
    fn mask(&self, b: &[u8; 16]) -> u64 {
        use core::arch::aarch64::*;
        // SAFETY: the load reads the sixteen bytes of `b`, at any alignment;
        // the rest is register arithmetic.
        unsafe {
            let v = vld1q_u8(b.as_ptr());
            let mut m = vcltq_u8(v, self.below);
            if self.any_eq {
                m = vorrq_u8(m, vceqq_u8(v, self.eq[0]));
                m = vorrq_u8(m, vceqq_u8(v, self.eq[1]));
                m = vorrq_u8(m, vceqq_u8(v, self.eq[2]));
                m = vorrq_u8(m, vceqq_u8(v, self.eq[3]));
            }
            if self.high {
                m = vorrq_u8(m, vcgeq_u8(v, vdupq_n_u8(0x80)));
            }
            /* Each lane narrowed to four bits: a 64-bit mask, lane by lane. */
            let nibbles = vshrn_n_u16(vreinterpretq_u16_u8(m), 4);
            vget_lane_u64(vreinterpret_u64_u8(nibbles), 0)
        }
    }
}

#[cfg(target_arch = "x86_64")]
struct Probe {
    bias: core::arch::x86_64::__m128i,
    below: core::arch::x86_64::__m128i,
    eq: [core::arch::x86_64::__m128i; 4],
    any_eq: bool,
    high: bool,
}

#[cfg(target_arch = "x86_64")]
#[allow(
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "SSE2 takes bytes as i8, and answers its mask as i32: the bits are the same"
)]
#[cfg_attr(
    dylint_lib = "nupur_lints",
    allow(
        c_integer_outside_int,
        reason = "a byte reinterpreted as SSE2's i8 lane, bit for bit"
    )
)]
impl Probe {
    /* SSE2 compares are signed, so "below" is asked of the bytes shifted
     * by 0x80 (an unsigned compare made signed). */
    #[inline(always)]
    fn new(set: &ByteSet) -> Probe {
        use core::arch::x86_64::*;
        // SAFETY: SSE2 is part of every x86_64 target; these broadcast a byte.
        unsafe {
            Probe {
                bias: _mm_set1_epi8(i8::MIN),
                below: _mm_set1_epi8((set.below ^ 0x80) as i8),
                eq: [
                    _mm_set1_epi8(set.eq[0] as i8),
                    _mm_set1_epi8(set.eq[1] as i8),
                    _mm_set1_epi8(set.eq[2] as i8),
                    _mm_set1_epi8(set.eq[3] as i8),
                ],
                any_eq: set.n_eq > 0,
                high: set.high,
            }
        }
    }

    #[inline(always)]
    fn mask(&self, b: &[u8; 16]) -> u64 {
        use core::arch::x86_64::*;
        // SAFETY: the load reads the sixteen bytes of `b`, at any alignment;
        // the rest is register arithmetic.
        unsafe {
            let v = _mm_loadu_si128(b.as_ptr().cast::<__m128i>());
            let mut m = _mm_cmplt_epi8(_mm_xor_si128(v, self.bias), self.below);
            if self.any_eq {
                m = _mm_or_si128(m, _mm_cmpeq_epi8(v, self.eq[0]));
                m = _mm_or_si128(m, _mm_cmpeq_epi8(v, self.eq[1]));
                m = _mm_or_si128(m, _mm_cmpeq_epi8(v, self.eq[2]));
                m = _mm_or_si128(m, _mm_cmpeq_epi8(v, self.eq[3]));
            }
            if self.high {
                /* A byte from 0x80 up has its top bit set. */
                m = _mm_or_si128(m, v);
            }
            u64::from(_mm_movemask_epi8(m) as u32 & 0xffff)
        }
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
struct Probe<'s>(&'s ByteSet);

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
impl<'s> Probe<'s> {
    #[inline(always)]
    fn new(set: &'s ByteSet) -> Probe<'s> {
        Probe(set)
    }

    #[inline(always)]
    fn mask(&self, b: &[u8; 16]) -> u64 {
        b.iter().enumerate().fold(
            0,
            |m, (k, &c)| if self.0.contains(c) { m | 1 << k } else { m },
        )
    }
}

/// Past every whole eight-byte block from `i` that holds no byte of `set`,
/// in plain Rust: a second definition, which the tests hold [`find`] to.
#[cfg(test)]
#[inline]
fn swar_skip(s: &[u8], mut i: usize, set: &ByteSet) -> usize {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let has_less =
        |x: u64, n: u8| n != 0 && x.wrapping_sub(ONES.wrapping_mul(u64::from(n))) & !x & HIGHS != 0;
    let has_byte = |x: u64, b: u8| has_less(x ^ ONES.wrapping_mul(u64::from(b)), 1);
    while let Some(chunk) = s.get(i..i + 8) {
        let mut word = [0u8; 8];
        word.copy_from_slice(chunk);
        let x = u64::from_le_bytes(word);
        let hit = (set.below > 0x80 || has_less(x, set.below))
            || (set.high && x & HIGHS != 0)
            || set.eq.iter().take(set.n_eq).any(|&e| has_byte(x, e));
        if hit {
            return i;
        }
        i += 8;
    }
    i
}

#[cfg(test)]
#[allow(
    clippy::disallowed_methods,
    clippy::cast_possible_truncation,
    reason = "test input, built freely"
)]
mod tests {
    use super::{find, put_again, put_block, swar_skip, ByteSet};

    #[test]
    fn put_again_copies_within_and_needs_both_blocks() {
        let mut out = Vec::with_capacity(80);
        out.extend_from_slice(b"0123456789abcdefghijklmnopqrstuvwxyzABCDEF");
        assert!(put_again(&mut out, 2, 5));
        assert_eq!(&out[42..], b"23456");
        assert!(put_again(&mut out, 10, 32));
        assert_eq!(&out[47..], b"abcdefghijklmnopqrstuvwxyzABCDEF");
        /* 32 bytes from `from` must be written: 79 - 48 is 31. */
        assert_eq!(out.len(), 79);
        assert!(!put_again(&mut out, 48, 1));
        assert!(!put_again(&mut out, 0, 33));
        /* One byte of room is not 32. */
        assert!(!put_again(&mut out, 0, 1));
        assert_eq!(out.len(), 79);
    }

    #[test]
    fn put_block_keeps_a_prefix_and_needs_the_whole_room() {
        let mut out = Vec::with_capacity(20);
        out.extend_from_slice(b"ab");
        assert!(put_block(&mut out, b"0123456789abcdef", 3));
        assert_eq!(out, b"ab012");
        assert!(put_block(&mut out, b"XYZ", 0));
        assert_eq!(out, b"ab012");
        /* 15 bytes of room left: not a block of 16, and nothing changes. */
        assert_eq!(out.capacity() - out.len(), 15);
        assert!(!put_block(&mut out, b"0123456789abcdef", 1));
        assert!(
            !put_block(&mut out, b"xy", 3),
            "more kept than the block holds"
        );
        assert_eq!(out, b"ab012");
        assert!(put_block(&mut out, b"0123456789abcde", 15));
        assert_eq!(out, b"ab0120123456789abcde");
        assert_eq!(out.len(), out.capacity());
        assert!(!put_block(&mut out, b"z", 1));
        assert!(put_block(&mut out, &[], 0));
    }

    /// [`find`] over the plain-Rust path instead of the vector one.
    fn find_swar(s: &[u8], from: usize, set: &ByteSet) -> usize {
        let mut i = swar_skip(s, from.min(s.len()), set);
        while let Some(&b) = s.get(i) {
            if set.contains(b) {
                return i;
            }
            i += 1;
        }
        i
    }

    /// The definition, from the set's own parts rather than its table.
    fn scalar(s: &[u8], from: usize, set: &ByteSet) -> usize {
        let member = |b: u8| {
            b < set.below
                || (set.high && b >= 0x80)
                || set.eq.iter().take(set.n_eq).any(|&e| e == b)
        };
        (from.min(s.len())..s.len())
            .find(|&i| member(s[i]))
            .unwrap_or(s.len())
    }

    #[test]
    fn every_path_agrees_with_the_definition() {
        let sets = [
            ByteSet::new(0x20, b"\"\\", false),
            ByteSet::new(0x20, b"\"\\/\xe2", false),
            ByteSet::new(0x20, b"\"\\", true),
            ByteSet::new(0x20, b"\"\\/\xe2", true),
            ByteSet::new(0, b"\"\\", false),
            ByteSet::new(0, b"", true),
            ByteSet::new(0, b"", false),
            ByteSet::new(0x80, b"", false),
            ByteSet::new(0xff, b"\xff", false),
        ];
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..40_000 {
            let len = (next() % 80) as usize;
            /* Mostly plain bytes, with a few of every kind: a match lands
             * anywhere in a block, at a block's edge, or nowhere. */
            let s: Vec<u8> = (0..len)
                .map(|_| {
                    let r = next();
                    match r % 23 {
                        0 => (r >> 8) as u8,
                        1 => b'"',
                        2 => b'\\',
                        3 => b'/',
                        4 => 0xe2,
                        5 => (r >> 8) as u8 & 0x1f,
                        _ => b'a' + (r >> 8) as u8 % 26,
                    }
                })
                .collect();
            for set in &sets {
                for from in [0, 1, 7, 15, 16, 17, len.saturating_sub(1), len, len + 3] {
                    let want = scalar(&s, from, set);
                    assert_eq!(find(&s, from, set), want, "{s:?} from {from} {set:?}");
                    assert_eq!(
                        find_swar(&s, from, set),
                        want,
                        "swar {s:?} from {from} {set:?}"
                    );
                }
            }
        }
    }
}
