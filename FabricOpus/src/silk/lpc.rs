//! SILK's short-term predictor (RFC 6716 sections 4.2.7.5): normalized line spectral frequencies decoded from two
//! codebook stages, kept apart by the stabilizer, turned into prediction filter coefficients, and checked (and
//! bandwidth-expanded) until the filter is stable. With RFC 8251's fixes to the stabilizer and the stability check.

use super::macros::{
    clz32, inverse32_varq, rshift_round, rshift_round64, sat16, smlawb, smmul, smulbb, smulww, sqrt_approx, sub_sat32,
};
use super::tables::*;

const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;
const NLSF_W_Q: u32 = 2;
const MAX_LPC_STABILIZE_ITERATIONS: usize = 16;

/// A two-stage NLSF codebook (`silk_NLSF_CB_struct`).
#[derive(Debug)]
pub struct NlsfCodebook {
    pub n_vectors: usize,
    pub order: usize,
    pub quant_step_size_q16: i32,
    pub cb1_nlsf_q8: &'static [u8],
    pub cb1_icdf: &'static [u8],
    pub pred_q8: &'static [u8],
    pub ec_sel: &'static [u8],
    pub ec_icdf: &'static [u8],
    pub delta_min_q15: &'static [i16],
}

/// SILK_FIX_CONST(c, q): c in Q`q`, rounded.
const fn fix_const(c: f64, q: u32) -> i32 {
    (c * (1i64 << q) as f64 + 0.5) as i32
}

pub static NLSF_CB_NB_MB: NlsfCodebook = NlsfCodebook {
    n_vectors: 32,
    order: 10,
    quant_step_size_q16: fix_const(0.18, 16),
    cb1_nlsf_q8: &NLSF_CB1_NB_MB_Q8,
    cb1_icdf: &NLSF_CB1_ICDF_NB_MB,
    pred_q8: &NLSF_PRED_NB_MB_Q8,
    ec_sel: &NLSF_CB2_SELECT_NB_MB,
    ec_icdf: &NLSF_CB2_ICDF_NB_MB,
    delta_min_q15: &NLSF_DELTA_MIN_NB_MB_Q15,
};

pub static NLSF_CB_WB: NlsfCodebook = NlsfCodebook {
    n_vectors: 32,
    order: 16,
    quant_step_size_q16: fix_const(0.15, 16),
    cb1_nlsf_q8: &NLSF_CB1_WB_Q8,
    cb1_icdf: &NLSF_CB1_ICDF_WB,
    pred_q8: &NLSF_PRED_WB_Q8,
    ec_sel: &NLSF_CB2_SELECT_WB,
    ec_icdf: &NLSF_CB2_ICDF_WB,
    delta_min_q15: &NLSF_DELTA_MIN_WB_Q15,
};

/// The entropy table offsets and predictor coefficients for first-stage vector `cb1_index`.
pub fn nlsf_unpack(ec_ix: &mut [i16; 16], pred_q8: &mut [u8; 16], cb: &NlsfCodebook, cb1_index: usize) {
    let order = cb.order;
    let sel = cb.ec_sel.get(cb1_index * order / 2..).unwrap_or(&[]);
    for i in (0..order).step_by(2) {
        let entry = sel.get(i / 2).copied().unwrap_or(0);
        ec_ix[i] = ((((entry >> 1) & 7) as i32) * (2 * NLSF_QUANT_MAX_AMPLITUDE + 1)) as i16;
        pred_q8[i] = cb.pred_q8.get(i + usize::from(entry & 1) * (order - 1)).copied().unwrap_or(0);
        ec_ix[i + 1] = ((((entry >> 5) & 7) as i32) * (2 * NLSF_QUANT_MAX_AMPLITUDE + 1)) as i16;
        pred_q8[i + 1] = cb.pred_q8.get(i + usize::from((entry >> 4) & 1) * (order - 1) + 1).copied().unwrap_or(0);
    }
}

fn weights_laroia(w: &mut [i16; 16], nlsf: &[i16; 16], d: usize) {
    let inv = |x: i32| (1i32 << (15 + NLSF_W_Q)) / x.max(1);
    let mut tmp1 = inv(i32::from(nlsf[0]));
    let mut tmp2 = inv(i32::from(nlsf[1]) - i32::from(nlsf[0]));
    w[0] = (tmp1 + tmp2).min(i32::from(i16::MAX)) as i16;
    let mut k = 1;
    while k + 1 < d {
        tmp1 = inv(i32::from(nlsf[k + 1]) - i32::from(nlsf[k]));
        w[k] = (tmp1 + tmp2).min(i32::from(i16::MAX)) as i16;
        tmp2 = inv(i32::from(nlsf[k + 2]) - i32::from(nlsf[k + 1]));
        w[k + 1] = (tmp1 + tmp2).min(i32::from(i16::MAX)) as i16;
        k += 2;
    }
    tmp1 = inv((1 << 15) - i32::from(nlsf[d - 1]));
    w[d - 1] = (tmp1 + tmp2).min(i32::from(i16::MAX)) as i16;
}

/// Decodes the NLSFs (Q15) from their codebook indices (the first-stage vector, then one residual per coefficient).
pub fn nlsf_decode(nlsf: &mut [i16; 16], indices: &[i8; 17], cb: &NlsfCodebook) {
    let order = cb.order;
    let cb1 = usize::try_from(indices[0]).unwrap_or(0).min(cb.n_vectors - 1);
    for (i, v) in nlsf.iter_mut().enumerate().take(order) {
        *v = (i32::from(cb.cb1_nlsf_q8.get(cb1 * order + i).copied().unwrap_or(0)) << 7) as i16;
    }
    let mut ec_ix = [0i16; 16];
    let mut pred_q8 = [0u8; 16];
    nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, cb1);
    // Predictive residual dequantizer
    let mut res_q10 = [0i16; 16];
    let mut out_q10: i32 = 0;
    for i in (0..order).rev() {
        let pred_q10 = smulbb(out_q10, i32::from(pred_q8[i])) >> 8;
        out_q10 = i32::from(indices[i + 1]) << 10;
        if out_q10 > 0 {
            out_q10 -= fix_const(0.1, 10);
        } else if out_q10 < 0 {
            out_q10 += fix_const(0.1, 10);
        }
        out_q10 = smlawb(pred_q10, out_q10, cb.quant_step_size_q16);
        res_q10[i] = out_q10 as i16;
    }
    let mut w = [0i16; 16];
    weights_laroia(&mut w, nlsf, order);
    for i in 0..order {
        let w_q9 = sqrt_approx(i32::from(w[i]) << (18 - NLSF_W_Q));
        let tmp = i32::from(nlsf[i]) + (i32::from(res_q10[i]) << 14) / w_q9.max(1);
        nlsf[i] = tmp.clamp(0, 32767) as i16;
    }
    nlsf_stabilize(&mut nlsf[..order], cb.delta_min_q15);
}

/// Moves the NLSFs apart (and away from 0 and pi) to at least the codebook's minimum distances.
pub fn nlsf_stabilize(nlsf: &mut [i16], delta_min: &[i16]) {
    let l = nlsf.len();
    if l == 0 || delta_min.len() < l + 1 {
        return;
    }
    let dm = |i: usize| i32::from(delta_min[i]);
    for _ in 0..20 {
        let mut min_diff = i32::from(nlsf[0]) - dm(0);
        let mut big_i = 0;
        for i in 1..l {
            let diff = i32::from(nlsf[i]) - (i32::from(nlsf[i - 1]) + dm(i));
            if diff < min_diff {
                min_diff = diff;
                big_i = i;
            }
        }
        let diff = (1 << 15) - (i32::from(nlsf[l - 1]) + dm(l));
        if diff < min_diff {
            min_diff = diff;
            big_i = l;
        }
        if min_diff >= 0 {
            return;
        }
        if big_i == 0 {
            nlsf[0] = delta_min[0];
        } else if big_i == l {
            nlsf[l - 1] = ((1 << 15) - dm(l)) as i16;
        } else {
            let mut min_center: i32 = (0..big_i).map(dm).sum();
            min_center += dm(big_i) >> 1;
            let mut max_center: i32 = 1 << 15;
            for k in (big_i + 1..=l).rev() {
                max_center -= dm(k);
            }
            max_center -= dm(big_i) >> 1;
            let sum = i32::from(nlsf[big_i - 1]) + i32::from(nlsf[big_i]);
            let center = rshift_round(sum, 1);
            let center = if min_center > max_center { center.clamp(max_center, min_center) } else { center.clamp(min_center, max_center) };
            nlsf[big_i - 1] = (center - (dm(big_i) >> 1)) as i16;
            nlsf[big_i] = (i32::from(nlsf[big_i - 1]) + dm(big_i)) as i16;
        }
    }
    // Fall back: sort, then push apart in both directions
    nlsf.sort_unstable();
    nlsf[0] = nlsf[0].max(delta_min[0]);
    for i in 1..l {
        // (RFC 8251 section 7: saturating, so huge values can't wrap)
        let floor = (i32::from(nlsf[i - 1]) + dm(i)).clamp(i32::from(i16::MIN), i32::from(i16::MAX));
        nlsf[i] = i32::from(nlsf[i]).max(floor) as i16;
    }
    nlsf[l - 1] = i32::from(nlsf[l - 1]).min((1 << 15) - dm(l)) as i16;
    for i in (0..l - 1).rev() {
        nlsf[i] = i32::from(nlsf[i]).min(i32::from(nlsf[i + 1]) - dm(i + 1)) as i16;
    }
}

fn find_poly(out: &mut [i32; 9], c_lsf: &[i32], dd: usize) {
    out[0] = 1 << 16;
    out[1] = -c_lsf[0];
    for k in 1..dd {
        let ftmp = c_lsf[2 * k];
        out[k + 1] = (out[k - 1] << 1).wrapping_sub(rshift_round64(i64::from(ftmp) * i64::from(out[k]), 16) as i32);
        for n in (2..=k).rev() {
            out[n] = out[n].wrapping_add(out[n - 2].wrapping_sub(rshift_round64(i64::from(ftmp) * i64::from(out[n - 1]), 16) as i32));
        }
        out[1] = out[1].wrapping_sub(ftmp);
    }
}

/// Chirps (bandwidth-expands) a Q12 filter by `chirp_q16`.
pub fn bwexpander(ar: &mut [i16], chirp_q16: i32) {
    let d = ar.len();
    if d == 0 {
        return;
    }
    let mut chirp = chirp_q16;
    let minus_one = chirp - 65536;
    for v in ar.iter_mut().take(d - 1) {
        *v = rshift_round(chirp.wrapping_mul(i32::from(*v)), 16) as i16;
        chirp += rshift_round(chirp.wrapping_mul(minus_one), 16);
    }
    ar[d - 1] = rshift_round(chirp.wrapping_mul(i32::from(ar[d - 1])), 16) as i16;
}

fn bwexpander_32(ar: &mut [i32], chirp_q16: i32) {
    let d = ar.len();
    if d == 0 {
        return;
    }
    let mut chirp = chirp_q16;
    let minus_one = chirp - 65536;
    for v in ar.iter_mut().take(d - 1) {
        *v = smulww(chirp, *v);
        chirp += rshift_round(chirp.wrapping_mul(minus_one), 16);
    }
    ar[d - 1] = smulww(chirp, ar[d - 1]);
}

/// The prediction filter (Q12) for NLSFs `nlsf`, made stable.
pub fn nlsf2a(a_q12: &mut [i16], nlsf: &[i16]) {
    const ORDERING16: [usize; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
    const ORDERING10: [usize; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];
    let d = nlsf.len().min(a_q12.len());
    if d != 10 && d != 16 {
        return;
    }
    let ordering: &[usize] = if d == 16 { &ORDERING16 } else { &ORDERING10 };
    let mut cos_lsf = [0i32; 16];
    for k in 0..d {
        let v = i32::from(nlsf[k]).clamp(0, 32767);
        let f_int = (v >> 8) as usize;
        let f_frac = v - ((f_int as i32) << 8);
        let cos_val = i32::from(LSF_COS_TAB_Q12[f_int]);
        let delta = i32::from(LSF_COS_TAB_Q12[f_int + 1]) - cos_val;
        cos_lsf[ordering[k]] = rshift_round((cos_val << 8) + delta * f_frac, 4);
    }
    let dd = d >> 1;
    let mut p = [0i32; 9];
    let mut q = [0i32; 9];
    let odd: Vec<i32> = cos_lsf[1..d].to_vec();
    find_poly(&mut p, &cos_lsf[..d], dd);
    find_poly(&mut q, &odd, dd);
    let mut a32 = [0i32; 16];
    for k in 0..dd {
        let ptmp = p[k + 1].wrapping_add(p[k]);
        let qtmp = q[k + 1].wrapping_sub(q[k]);
        a32[k] = qtmp.wrapping_neg().wrapping_sub(ptmp);
        a32[d - k - 1] = qtmp.wrapping_sub(ptmp);
    }
    let a32 = &mut a32[..d];
    let mut i = 0;
    while i < 10 {
        let (mut maxabs, mut idx) = (0i32, 0usize);
        for (k, &v) in a32.iter().enumerate() {
            let absval = v.wrapping_abs();
            if absval > maxabs {
                maxabs = absval;
                idx = k;
            }
        }
        maxabs = rshift_round(maxabs, 5);
        if maxabs > i32::from(i16::MAX) {
            maxabs = maxabs.min(163838);
            let sc_q16 = fix_const(0.999, 16) - ((maxabs - i32::from(i16::MAX)) << 14) / ((maxabs.wrapping_mul(idx as i32 + 1)) >> 2).max(1);
            bwexpander_32(a32, sc_q16);
        } else {
            break;
        }
        i += 1;
    }
    if i == 10 {
        for k in 0..d {
            a_q12[k] = sat16(rshift_round(a32[k], 5)) as i16;
            a32[k] = i32::from(a_q12[k]) << 5;
        }
    } else {
        for k in 0..d {
            a_q12[k] = rshift_round(a32[k], 5) as i16;
        }
    }
    for i in 0..MAX_LPC_STABILIZE_ITERATIONS {
        if lpc_inverse_pred_gain(&a_q12[..d]) < fix_const(1.0 / 1e4, 30) {
            bwexpander_32(a32, 65536 - (2 << i));
            for k in 0..d {
                a_q12[k] = rshift_round(a32[k], 5) as i16;
            }
        } else {
            break;
        }
    }
}

/// The inverse prediction gain of a Q12 filter in Q30, or 0 when the filter is unstable.
pub fn lpc_inverse_pred_gain(a_q12: &[i16]) -> i32 {
    const QA: u32 = 24;
    let a_limit = fix_const(0.99975, QA);
    let order = a_q12.len();
    let mut a = [[0i32; 16]; 2];
    let mut dc_resp = 0i32;
    for (k, &v) in a_q12.iter().enumerate() {
        dc_resp += i32::from(v);
        a[order & 1][k] = i32::from(v) << (QA - 12);
    }
    if dc_resp >= 4096 {
        return 0;
    }
    let mul32_frac_q = |x: i32, y: i32, q: u32| rshift_round64(i64::from(x) * i64::from(y), q) as i32;
    let mut inv_gain_q30: i32 = 1 << 30;
    let mut cur = order & 1;
    for k in (1..order).rev() {
        let ak = a[cur][k];
        if ak > a_limit || ak < -a_limit {
            return 0;
        }
        let rc_q31 = -(ak << (31 - QA));
        let rc_mult1_q30 = (1i32 << 30) - smmul(rc_q31, rc_q31);
        let mult2q = 32 - clz32(rc_mult1_q30.wrapping_abs());
        let rc_mult2 = inverse32_varq(rc_mult1_q30, mult2q + 30);
        inv_gain_q30 = smmul(inv_gain_q30, rc_mult1_q30) << 2;
        let old = cur;
        let new = k & 1;
        for n in 0..k {
            let tmp = sub_sat32(a[old][n], mul32_frac_q(a[old][k - n - 1], rc_q31, 31));
            // (RFC 8251 section 6: a coefficient that doesn't fit in 32 bits means the filter is unstable)
            let tmp64 = rshift_round64(i64::from(tmp) * i64::from(rc_mult2), mult2q.max(1) as u32);
            if tmp64 > i64::from(i32::MAX) || tmp64 < i64::from(i32::MIN) {
                return 0;
            }
            a[new][n] = tmp64 as i32;
        }
        cur = new;
    }
    let a0 = a[cur][0];
    if a0 > a_limit || a0 < -a_limit {
        return 0;
    }
    let rc_q31 = -(a0 << (31 - QA));
    let rc_mult1_q30 = (1i32 << 30) - smmul(rc_q31, rc_q31);
    smmul(inv_gain_q30, rc_mult1_q30) << 2
}

/// The prediction residual of `input` through the Q12 filter `b` (the first `b.len()` outputs are 0).
pub fn lpc_analysis_filter(out: &mut [i16], input: &[i16], b: &[i16], len: usize) {
    let d = b.len();
    let len = len.min(out.len()).min(input.len());
    for ix in d..len {
        let mut acc: i32 = 0;
        for (j, &bj) in b.iter().enumerate() {
            acc = acc.wrapping_add(smulbb(i32::from(input[ix - 1 - j]), i32::from(bj)));
        }
        let o = (i32::from(input[ix]) << 12).wrapping_sub(acc);
        out[ix] = sat16(rshift_round(o, 12)) as i16;
    }
    for v in out.iter_mut().take(d.min(len)) {
        *v = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stabilized_nlsfs_keep_their_distances() {
        let mut nlsf = [100i16, 90, 5000, 5001, 32700, 200, 9000, 9000, 20000, 32767];
        nlsf_stabilize(&mut nlsf, &NLSF_DELTA_MIN_NB_MB_Q15);
        assert!(i32::from(nlsf[0]) >= i32::from(NLSF_DELTA_MIN_NB_MB_Q15[0]));
        for i in 1..10 {
            assert!(i32::from(nlsf[i]) - i32::from(nlsf[i - 1]) >= i32::from(NLSF_DELTA_MIN_NB_MB_Q15[i]), "{nlsf:?}");
        }
        assert!(i32::from(nlsf[9]) <= 32768 - i32::from(NLSF_DELTA_MIN_NB_MB_Q15[10]));
    }

    #[test]
    fn evenly_spaced_nlsfs_give_a_flat_filter() {
        // NLSFs spread evenly over 0..pi are the all-zero predictor
        for d in [10usize, 16] {
            let nlsf: Vec<i16> = (1..=d).map(|i| (i * 32768 / (d + 1)) as i16).collect();
            let mut a = vec![0i16; d];
            nlsf2a(&mut a, &nlsf);
            assert!(a.iter().all(|&v| v.abs() < 64), "{a:?}");
        }
    }

    #[test]
    fn every_codebook_vector_gives_a_stable_filter() {
        for cb in [&NLSF_CB_NB_MB, &NLSF_CB_WB] {
            for v in 0..cb.n_vectors {
                let mut indices = [0i8; 17];
                indices[0] = v as i8;
                let mut nlsf = [0i16; 16];
                nlsf_decode(&mut nlsf, &indices, cb);
                let mut a = [0i16; 16];
                nlsf2a(&mut a[..cb.order], &nlsf[..cb.order]);
                assert!(lpc_inverse_pred_gain(&a[..cb.order]) > 0, "vector {v}");
            }
        }
    }

    #[test]
    fn unstable_filters_have_no_gain() {
        // 1 - 1.5 z^-1: a pole outside the unit circle
        assert_eq!(lpc_inverse_pred_gain(&[6144, 0, 0, 0, 0, 0, 0, 0, 0, 0]), 0);
        // the empty predictor has a gain of one
        assert_eq!(lpc_inverse_pred_gain(&[0; 10]), 1 << 30);
    }

    #[test]
    fn bandwidth_expansion_shrinks_coefficients() {
        let mut a = [4000i16, -3000, 2000, -1000];
        bwexpander(&mut a, 60000);
        assert!(a[0] < 4000 && a[1] > -3000 && a[3] > -1000);
    }

    #[test]
    fn the_analysis_filter_whitens_a_predictable_signal() {
        // x[n] = x[n-1] / 2 exactly, through the filter 0.5 z^-1 (2048 in Q12), leaves nothing after the start
        let input: Vec<i16> = (0..20).map(|i| (16384 >> i) as i16).collect();
        let mut out = vec![99i16; 20];
        lpc_analysis_filter(&mut out, &input, &[2048], 20);
        assert_eq!(out[0], 0);
        assert!(out[1..].iter().all(|&v| v.abs() <= 1), "{out:?}");
    }
}
