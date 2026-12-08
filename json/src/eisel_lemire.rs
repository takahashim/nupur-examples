//! Decimal to double, as the json gem's parser does it: Eisel-Lemire over a
//! mantissa of at most 18 digits and a power of ten, ported from json
//! 3.1.0's `ext/json/ext/vendor/fast_float_parser.h` (`ffp_s2d`), itself a
//! C port of fast_float's `compute_float`. The port is faithful on purpose -
//! json's variant omits fast_float's fallback for the rare case the product
//! is too close to call - so the answer is json's own, bit for bit.
//!
//! Copyright (c) 2021 The fast_float authors. Used under the MIT license:
//!
//! Permission is hereby granted, free of charge, to any person obtaining a
//! copy of this software and associated documentation files (the
//! "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit
//! persons to whom the Software is furnished to do so, subject to the
//! following conditions:
//!
//! The above copyright notice and this permission notice shall be included
//! in all copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
//! OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//! MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN
//! NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
//! DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
//! OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE
//! USE OR OTHER DEALINGS IN THE SOFTWARE.

use crate::eisel_lemire_table::POWER_OF_FIVE_128;

const SMALLEST_POWER_OF_FIVE: i64 = -342;
const SMALLEST_POW10: i64 = -342;
const LARGEST_POW10: i64 = 308;
const MIN_RTE: i64 = -4;
const MAX_RTE: i64 = 23;
const MANTISSA_BITS: u32 = 52;
const MIN_EXPONENT: i32 = -1023;
const INFINITE_POWER: i32 = 0x7FF;

/// `floor(log2(10^q)) + q + 63`, as the paper computes it.
#[inline(always)]
fn power(q: i32) -> i32 {
    (((152_170 + 65_536) * q) >> 16) + 63
}

#[inline(always)]
fn mul128(a: u64, b: u64) -> (u64, u64) {
    let p = u128::from(a) * u128::from(b);
    ((p >> 64) as u64, p as u64)
}

#[inline(always)]
fn word(i: usize) -> u64 {
    POWER_OF_FIVE_128.get(i).copied().unwrap_or(0)
}

/// `w * 10^q`, negated when `neg`: `w` exact (at most 18 digits).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "the C's own casts, ported: every value is within the type it is cast to here"
)]
pub fn s2d(q: i64, w: u64, neg: bool) -> f64 {
    if w == 0 {
        return if neg { -0.0 } else { 0.0 };
    }
    let sign = u64::from(neg) << 63;
    if q < SMALLEST_POW10 {
        return f64::from_bits(sign);
    }
    if q > LARGEST_POW10 {
        return f64::from_bits(sign | ((INFINITE_POWER as u64) << MANTISSA_BITS));
    }

    let lz = w.leading_zeros();
    let w = w << lz;

    /* compute_product_approximation<mantissa_bits + 3 = 55>: precision_mask = 0x1FF. */
    let index = 2 * (q - SMALLEST_POWER_OF_FIVE) as usize;
    let (mut prod_hi, mut prod_lo) = mul128(w, word(index));
    if prod_hi & 0x1FF == 0x1FF {
        let (sp_hi, _sp_lo) = mul128(w, word(index + 1));
        prod_lo = prod_lo.wrapping_add(sp_hi);
        if sp_hi > prod_lo {
            prod_hi = prod_hi.wrapping_add(1);
        }
    }

    let upperbit = (prod_hi >> 63) as i32;
    let shift = upperbit + 64 - MANTISSA_BITS as i32 - 3;
    let mut mantissa = prod_hi >> shift;
    let mut power2 = power(q as i32) + upperbit - lz as i32 - MIN_EXPONENT;

    if power2 <= 0 {
        /* subnormal */
        if -power2 + 1 >= 64 {
            return f64::from_bits(sign);
        }
        mantissa >>= -power2 + 1;
        mantissa += mantissa & 1;
        mantissa >>= 1;
        let p2: u64 = if mantissa < (1u64 << MANTISSA_BITS) {
            0
        } else {
            1
        };
        return f64::from_bits(sign | (p2 << MANTISSA_BITS) | mantissa);
    }

    /* round-to-even: if we land exactly between two doubles, round down. */
    if prod_lo <= 1
        && (MIN_RTE..=MAX_RTE).contains(&q)
        && mantissa & 3 == 1
        && (mantissa << shift) == prod_hi
    {
        mantissa &= !1u64;
    }

    mantissa += mantissa & 1;
    mantissa >>= 1;
    if mantissa >= (2u64 << MANTISSA_BITS) {
        mantissa = 1u64 << MANTISSA_BITS;
        power2 += 1;
    }

    mantissa &= !(1u64 << MANTISSA_BITS); /* drop implicit bit */
    if power2 >= INFINITE_POWER {
        return f64::from_bits(sign | ((INFINITE_POWER as u64) << MANTISSA_BITS));
    }
    f64::from_bits(sign | ((power2 as u64) << MANTISSA_BITS) | mantissa)
}

#[cfg(test)]
mod tests {
    use super::s2d;

    /// The digits of a number of at most 18 significant digits, split as
    /// the parser splits them, decoded here and by std, which rounds
    /// correctly.
    fn check(m: u64, q: i64) {
        let text = format!("{m}e{q}");
        let want: f64 = text.parse().unwrap();
        assert_eq!(s2d(q, m, false).to_bits(), want.to_bits(), "{text}");
        assert_eq!(s2d(q, m, true).to_bits(), (-want).to_bits(), "-{text}");
    }

    #[test]
    fn agrees_with_correct_rounding() {
        for (m, q) in [
            (1, 0),
            (15, -1),
            (65613616999999977, -15),
            (17976931348623157, 292),
            (5, -324),
            (1, -400),
            (1, 400),
            (123456789012345678, -30),
        ] {
            check(m, q);
        }
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..300_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let m = x % 1_000_000_000_000_000_000;
            let q = (x >> 40) as i64 % 330 - 165;
            check(m, q);
        }
    }
}
