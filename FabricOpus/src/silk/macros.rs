//! SILK's fixed-point arithmetic (`macros.h`, `SigProc_FIX.h`, `Inlines.h`): 32-bit multiplies keeping the top bits,
//! rounding shifts, saturation, and the approximate divisions and square root the decoder uses. Overflow wraps, as
//! it does in the reference's builds, so damaged streams decode to something rather than failing.

/// (a * b) >> 16, b taken as its low 16 bits.
#[inline]
pub fn smulwb(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b as i16)) >> 16) as i32
}

/// a + (b * c) >> 16, c taken as its low 16 bits.
#[inline]
pub fn smlawb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulwb(b, c))
}

/// The low 16 bits of each, multiplied.
#[inline]
pub fn smulbb(a: i32, b: i32) -> i32 {
    i32::from(a as i16).wrapping_mul(i32::from(b as i16))
}

#[inline]
pub fn smlabb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulbb(b, c))
}

/// (a * b) >> 16 in full 32 bits.
#[inline]
pub fn smulww(a: i32, b: i32) -> i32 {
    smulwb(a, b).wrapping_add(a.wrapping_mul(rshift_round(b, 16)))
}

#[inline]
pub fn smlaww(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulww(b, c))
}

/// (a * b) >> 32.
#[inline]
pub fn smmul(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 32) as i32
}

/// a >> shift, rounded.
#[inline]
pub fn rshift_round(a: i32, shift: u32) -> i32 {
    if shift == 0 {
        a
    } else if shift == 1 {
        (a >> 1).wrapping_add(a & 1)
    } else {
        ((a >> (shift - 1).min(31)).wrapping_add(1)) >> 1
    }
}

#[inline]
pub fn rshift_round64(a: i64, shift: u32) -> i64 {
    if shift == 0 {
        a
    } else if shift == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (shift - 1).min(63)) + 1) >> 1
    }
}

#[inline]
pub fn sat16(a: i32) -> i32 {
    a.clamp(i32::from(i16::MIN), i32::from(i16::MAX))
}

#[inline]
pub fn lshift(a: i32, shift: u32) -> i32 {
    a.wrapping_shl(shift)
}

/// a << shift, saturating.
pub fn lshift_sat32(a: i32, shift: u32) -> i32 {
    let shift = shift.min(31);
    let lo = i32::MIN >> shift;
    let hi = i32::MAX >> shift;
    a.clamp(lo, hi) << shift
}

pub fn sub_sat32(a: i32, b: i32) -> i32 {
    a.saturating_sub(b)
}

/// Leading zeros of a 32-bit value (32 for 0).
#[inline]
pub fn clz32(a: i32) -> i32 {
    (a as u32).leading_zeros() as i32
}

/// The 7 bits after the leading one, and the leading zeros.
pub fn clz_frac(a: i32) -> (i32, i32) {
    let lz = clz32(a);
    let frac = (a as u32).rotate_right((24 - lz).rem_euclid(32) as u32) as i32 & 0x7f;
    (lz, frac)
}

/// An approximate square root (within a few percent).
pub fn sqrt_approx(x: i32) -> i32 {
    if x <= 0 {
        return 0;
    }
    let (lz, frac) = clz_frac(x);
    let mut y: i32 = if lz & 1 != 0 { 32768 } else { 46214 };
    y >>= lz >> 1;
    smlawb(y, y, smulbb(213, frac))
}

/// About (a << q) / b.
pub fn div32_varq(a: i32, b: i32, q: i32) -> i32 {
    if b == 0 {
        return if a >= 0 { i32::MAX } else { i32::MIN };
    }
    let a_headrm = clz32(a.wrapping_abs()) - 1;
    let a_nrm = lshift(a, a_headrm.max(0) as u32);
    let b_headrm = clz32(b.wrapping_abs()) - 1;
    let b_nrm = lshift(b, b_headrm.max(0) as u32);
    let hi = b_nrm >> 16;
    if hi == 0 {
        return 0;
    }
    let b_inv = (i32::MAX >> 2) / hi;
    let mut result = smulwb(a_nrm, b_inv);
    let a_nrm = a_nrm.wrapping_sub(smmul(b_nrm, result).wrapping_shl(3));
    result = smlawb(result, a_nrm, b_inv);
    let lshift_by = 29 + a_headrm - b_headrm - q;
    if lshift_by < 0 {
        lshift_sat32(result, (-lshift_by) as u32)
    } else if lshift_by < 32 {
        result >> lshift_by
    } else {
        0
    }
}

/// About (1 << q) / b.
pub fn inverse32_varq(b: i32, q: i32) -> i32 {
    if b == 0 {
        return i32::MAX;
    }
    let b_headrm = clz32(b.wrapping_abs()) - 1;
    let b_nrm = lshift(b, b_headrm.max(0) as u32);
    let hi = b_nrm >> 16;
    if hi == 0 {
        return 0;
    }
    let b_inv = (i32::MAX >> 2) / hi;
    let mut result = b_inv.wrapping_shl(16);
    let err_q32 = ((1i32 << 29).wrapping_sub(smulwb(b_nrm, b_inv))).wrapping_shl(3);
    result = smlaww(result, err_q32, b_inv);
    let lshift_by = 61 - b_headrm - q;
    if lshift_by <= 0 {
        lshift_sat32(result, (-lshift_by) as u32)
    } else if lshift_by < 32 {
        result >> lshift_by
    } else {
        0
    }
}

/// SILK's pseudo-random generator.
#[inline]
pub fn rand(seed: i32) -> i32 {
    907633515i32.wrapping_add(seed.wrapping_mul(196314165))
}

/// About 2^(x / 128).
pub fn log2lin(in_log_q7: i32) -> i32 {
    if in_log_q7 < 0 {
        return 0;
    }
    if in_log_q7 >= 3967 {
        return i32::MAX;
    }
    let out = 1i32 << (in_log_q7 >> 7);
    let frac = in_log_q7 & 0x7f;
    let poly = smlawb(frac, smulbb(frac, 128 - frac), -174);
    if in_log_q7 < 2048 {
        out.wrapping_add(out.wrapping_mul(poly) >> 7)
    } else {
        out.wrapping_add((out >> 7).wrapping_mul(poly))
    }
}

/// About 128 * log2(x) (the encoder's; here it checks `log2lin`).
#[cfg(test)]
pub fn lin2log(in_lin: i32) -> i32 {
    let (lz, frac) = clz_frac(in_lin);
    ((31 - lz) << 7) + smlawb(frac, frac * (128 - frac), 179)
}

/// The energy of `x`, shifted right by the second value so it fits in 31 bits.
pub fn sum_sqr_shift(x: &[i16]) -> (i32, i32) {
    let len = x.len() as isize - 1;
    let mut nrg: i32 = 0;
    let mut shft = 0;
    let mut i: isize = 0;
    let at = |k: isize| i32::from(x[k as usize]);
    while i < len {
        nrg = nrg.wrapping_add(smulbb(at(i), at(i)));
        nrg = nrg.wrapping_add(smulbb(at(i + 1), at(i + 1)));
        if nrg < 0 {
            nrg = ((nrg as u32) >> 2) as i32;
            shft = 2;
            // (the reference goes on from this pair, so it is counted again, shifted)
            break;
        }
        i += 2;
    }
    while i < len {
        let tmp = smulbb(at(i), at(i)).wrapping_add(smulbb(at(i + 1), at(i + 1)));
        nrg = (nrg as u32).wrapping_add((tmp as u32) >> shft) as i32;
        if nrg < 0 {
            nrg = ((nrg as u32) >> 2) as i32;
            shft += 2;
        }
        i += 2;
    }
    if i == len {
        let tmp = smulbb(at(i), at(i));
        nrg = (nrg as u32).wrapping_add((tmp as u32) >> shft) as i32;
    }
    if (nrg as u32) & 0xC000_0000 != 0 {
        nrg = ((nrg as u32) >> 2) as i32;
        shft += 2;
    }
    (nrg, shft)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiplies_keep_the_top_bits() {
        assert_eq!(smulwb(1 << 16, 1234), 1234);
        assert_eq!(smulwb(-(1 << 20), 3), -48);
        assert_eq!(smulww(3 << 16, 5 << 16), 15 << 16);
        assert_eq!(smmul(1 << 30, 1 << 30), 1 << 28);
        assert_eq!(smulbb(0x1_0002, 3), 6);
    }

    #[test]
    fn rounding_shifts_round_half_up() {
        assert_eq!(rshift_round(5, 1), 3);
        assert_eq!(rshift_round(4, 1), 2);
        assert_eq!(rshift_round(6, 2), 2);
        assert_eq!(rshift_round(-6, 2), -1);
    }

    #[test]
    fn divisions_are_close() {
        for (a, b, q) in [(1000, 7, 16), (123_456, 789, 10), (-5000, 3, 8), (1 << 20, 1 << 18, 16)] {
            let exact = ((i64::from(a) << q) / i64::from(b)) as f64;
            let got = f64::from(div32_varq(a, b, q));
            assert!((got - exact).abs() <= exact.abs() * 1e-3 + 2.0, "{a}/{b}: {got} vs {exact}");
        }
        for (b, q) in [(1 << 16, 47), (12345, 40), (3 << 20, 46)] {
            let exact = ((1i128 << q) / i128::from(b)) as f64;
            let got = f64::from(inverse32_varq(b, q));
            assert!((got - exact).abs() <= exact * 1e-3 + 2.0, "1/{b}: {got} vs {exact}");
        }
    }

    #[test]
    fn log_and_lin_are_near_inverses() {
        for x in [1, 100, 65536, 1 << 20, 123_456_789] {
            let back = log2lin(lin2log(x));
            assert!((f64::from(back) - f64::from(x)).abs() <= f64::from(x) * 0.02 + 1.0, "{x} -> {back}");
        }
        assert_eq!(log2lin(-1), 0);
        assert_eq!(log2lin(7 << 7), 128);
        // (the top of the range, 31 in Q7 less one, is the largest value, as in the reference)
        assert_eq!(log2lin(3967), i32::MAX);
        assert!(log2lin(3966) < i32::MAX);
    }

    #[test]
    fn square_roots_are_close() {
        // within 10% for roots above 15, and 2.5% above 120
        for (x, tolerance) in [(400, 0.1), (10_000, 0.1), (1 << 20, 0.025), (987_654_321, 0.025)] {
            let r = f64::from(sqrt_approx(x));
            assert!((r - f64::from(x).sqrt()).abs() <= f64::from(x).sqrt() * tolerance, "{x}: {r}");
        }
        assert_eq!(sqrt_approx(0), 0);
    }

    #[test]
    fn energy_is_shifted_to_fit() {
        assert_eq!(sum_sqr_shift(&[3, 4]), (25, 0));
        assert_eq!(sum_sqr_shift(&[3, 4, 12]), (169, 0));
        // Loud: shifted to keep two leading zeros (the pair that overflowed is counted twice, as the reference does)
        let loud = [i16::MAX; 64];
        let (e, s) = sum_sqr_shift(&loud);
        assert!(e > 0 && e < 1 << 30 && s > 0);
        let exact = 64.0 * f64::from(i16::MAX) * f64::from(i16::MAX);
        let got = (i64::from(e) << s) as f64;
        assert!((got - exact).abs() < exact * 0.05, "{got} vs {exact}");
    }
}
