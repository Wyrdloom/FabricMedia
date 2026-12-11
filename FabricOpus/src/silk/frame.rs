//! One SILK frame (RFC 6716 sections 4.2.7 and 4.2.8; `decode_indices.c`, `decode_pulses.c`, `shell_coder.c`,
//! `code_signs.c`, `decode_parameters.c`, `gain_quant.c`, `decode_pitch.c`, `decode_core.c`): its side information
//! (signal type, gains, NLSFs, pitch lags and long-term filters, seed), its excitation pulses, and the synthesis that
//! runs them through the long-term (pitch) and short-term (LPC) predictors.

use super::lpc::{bwexpander, lpc_analysis_filter, nlsf2a, nlsf_decode, nlsf_unpack};
use super::macros::{div32_varq, inverse32_varq, log2lin, lshift_sat32, rand, rshift_round, sat16, smlawb, smulwb, smulww};
use super::tables::*;
use super::{ChannelState, LTP_ORDER, MAX_LPC_ORDER, TYPE_VOICED};
use crate::range::RangeDecoder;

pub const CODE_INDEPENDENTLY: i32 = 0;
pub const CODE_INDEPENDENTLY_NO_LTP_SCALING: i32 = 1;
pub const CODE_CONDITIONALLY: i32 = 2;
const MAX_PULSES: usize = 16;
const N_RATE_LEVELS: usize = 10;
const QUANT_LEVEL_ADJUST_Q10: i32 = 80;

/// What a frame's parameters decode to (`silk_decoder_control`).
#[derive(Clone, Debug, Default)]
pub struct Control {
    pub pitch_l: [i32; 4],
    pub gains_q16: [i32; 4],
    pub pred_coef_q12: [[i16; MAX_LPC_ORDER]; 2],
    pub ltp_coef_q14: [i16; LTP_ORDER * 4],
    pub ltp_scale_q14: i32,
}

/// Reads a frame's side information into `st.indices`.
pub fn decode_indices(st: &mut ChannelState, dec: &mut RangeDecoder, frame_index: usize, decode_lbrr: bool, cond_coding: i32) {
    let ix = if decode_lbrr || st.vad_flags.get(frame_index).copied().unwrap_or(false) {
        dec.icdf(&TYPE_OFFSET_VAD_ICDF, 8) + 2
    } else {
        dec.icdf(&TYPE_OFFSET_NO_VAD_ICDF, 8)
    };
    let ind = &mut st.indices;
    ind.signal_type = (ix >> 1) as i32;
    ind.quant_offset_type = (ix & 1) as i32;
    if cond_coding == CODE_CONDITIONALLY {
        ind.gains_indices[0] = dec.icdf(&DELTA_GAIN_ICDF, 8) as i8;
    } else {
        let msb = dec.icdf(&GAIN_ICDF[ind.signal_type.clamp(0, 2) as usize], 8) as i32;
        ind.gains_indices[0] = ((msb << 3) + dec.icdf(&UNIFORM8_ICDF, 8) as i32) as i8;
    }
    for g in ind.gains_indices.iter_mut().take(st.nb_subfr).skip(1) {
        *g = dec.icdf(&DELTA_GAIN_ICDF, 8) as i8;
    }
    let cb = st.nlsf_cb;
    let start = ((ind.signal_type >> 1) as usize) * cb.n_vectors;
    ind.nlsf_indices[0] = dec.icdf(cb.cb1_icdf.get(start..).unwrap_or(&[0]), 8) as i8;
    let mut ec_ix = [0i16; 16];
    let mut pred_q8 = [0u8; 16];
    nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, ind.nlsf_indices[0] as usize);
    for i in 0..cb.order {
        let mut v = dec.icdf(cb.ec_icdf.get(ec_ix[i].max(0) as usize..).unwrap_or(&[0]), 8) as i32;
        if v == 0 {
            v -= dec.icdf(&NLSF_EXT_ICDF, 8) as i32;
        } else if v == 8 {
            v += dec.icdf(&NLSF_EXT_ICDF, 8) as i32;
        }
        ind.nlsf_indices[i + 1] = (v - 4) as i8;
    }
    ind.nlsf_interp_coef_q2 = if st.nb_subfr == 4 { dec.icdf(&NLSF_INTERPOLATION_FACTOR_ICDF, 8) as i32 } else { 4 };
    if ind.signal_type == TYPE_VOICED {
        let mut absolute = true;
        if cond_coding == CODE_CONDITIONALLY && st.ec_prev_signal_type == TYPE_VOICED {
            let delta = dec.icdf(&PITCH_DELTA_ICDF, 8) as i32;
            if delta > 0 {
                ind.lag_index = st.ec_prev_lag_index + delta - 9;
                absolute = false;
            }
        }
        if absolute {
            ind.lag_index = dec.icdf(&PITCH_LAG_ICDF, 8) as i32 * (st.fs_khz >> 1);
            ind.lag_index += dec.icdf(st.pitch_lag_low_bits_icdf, 8) as i32;
        }
        st.ec_prev_lag_index = ind.lag_index;
        ind.contour_index = dec.icdf(st.pitch_contour_icdf, 8) as i32;
        ind.per_index = dec.icdf(&LTP_PER_INDEX_ICDF, 8) as i32;
        let table: &[u8] = match ind.per_index {
            0 => &LTP_GAIN_ICDF_0,
            1 => &LTP_GAIN_ICDF_1,
            _ => &LTP_GAIN_ICDF_2,
        };
        for l in ind.ltp_index.iter_mut().take(st.nb_subfr) {
            *l = dec.icdf(table, 8) as i8;
        }
        ind.ltp_scale_index = if cond_coding == CODE_INDEPENDENTLY { dec.icdf(&LTP_SCALE_ICDF, 8) as i32 } else { 0 };
    }
    st.ec_prev_signal_type = ind.signal_type;
    ind.seed = dec.icdf(&UNIFORM4_ICDF, 8) as i32;
}

fn shell_tables(level: usize) -> &'static [u8; 152] {
    match level {
        0 => &SHELL_CODE_TABLE0,
        1 => &SHELL_CODE_TABLE1,
        2 => &SHELL_CODE_TABLE2,
        _ => &SHELL_CODE_TABLE3,
    }
}

fn decode_split(dec: &mut RangeDecoder, p: i32, level: usize) -> (i32, i32) {
    if p <= 0 {
        return (0, 0);
    }
    let offset = usize::from(SHELL_CODE_TABLE_OFFSETS[(p as usize).min(16)]);
    let c1 = dec.icdf(shell_tables(level).get(offset..).unwrap_or(&[0]), 8) as i32;
    (c1, p - c1)
}

/// Splits `pulses4` pulses over 16 places, halving four times.
fn shell_decoder(out: &mut [i32], dec: &mut RangeDecoder, pulses4: i32) {
    let mut p3 = [0i32; 2];
    let mut p2 = [0i32; 4];
    let mut p1 = [0i32; 8];
    (p3[0], p3[1]) = decode_split(dec, pulses4, 3);
    (p2[0], p2[1]) = decode_split(dec, p3[0], 2);
    (p1[0], p1[1]) = decode_split(dec, p2[0], 1);
    (out[0], out[1]) = decode_split(dec, p1[0], 0);
    (out[2], out[3]) = decode_split(dec, p1[1], 0);
    (p1[2], p1[3]) = decode_split(dec, p2[1], 1);
    (out[4], out[5]) = decode_split(dec, p1[2], 0);
    (out[6], out[7]) = decode_split(dec, p1[3], 0);
    (p2[2], p2[3]) = decode_split(dec, p3[1], 2);
    (p1[4], p1[5]) = decode_split(dec, p2[2], 1);
    (out[8], out[9]) = decode_split(dec, p1[4], 0);
    (out[10], out[11]) = decode_split(dec, p1[5], 0);
    (p1[6], p1[7]) = decode_split(dec, p2[3], 1);
    (out[12], out[13]) = decode_split(dec, p1[6], 0);
    (out[14], out[15]) = decode_split(dec, p1[7], 0);
}

/// Reads a frame's excitation pulses (with their signs) into `pulses`.
pub fn decode_pulses(dec: &mut RangeDecoder, pulses: &mut [i32; 320], signal_type: i32, quant_offset_type: i32, frame_length: usize) {
    let rate_level = dec.icdf(&RATE_LEVELS_ICDF[(signal_type >> 1).clamp(0, 1) as usize], 8);
    let mut iter = frame_length >> 4;
    if iter * 16 < frame_length {
        iter += 1;
    }
    let iter = iter.min(20);
    let mut sum_pulses = [0i32; 20];
    let mut n_lshifts = [0i32; 20];
    for i in 0..iter {
        sum_pulses[i] = dec.icdf(&PULSES_PER_BLOCK_ICDF[rate_level.min(N_RATE_LEVELS - 1)], 8) as i32;
        while sum_pulses[i] == MAX_PULSES as i32 + 1 {
            n_lshifts[i] += 1;
            let skip = usize::from(n_lshifts[i] == 10);
            sum_pulses[i] = dec.icdf(&PULSES_PER_BLOCK_ICDF[N_RATE_LEVELS - 1][skip..], 8) as i32;
            if n_lshifts[i] > 30 {
                break;
            }
        }
    }
    for i in 0..iter {
        let block = &mut pulses[i * 16..i * 16 + 16];
        if sum_pulses[i] > 0 {
            shell_decoder(block, dec, sum_pulses[i]);
        } else {
            block.iter_mut().for_each(|v| *v = 0);
        }
    }
    for i in 0..iter {
        if n_lshifts[i] > 0 {
            let nls = n_lshifts[i];
            for v in pulses[i * 16..i * 16 + 16].iter_mut() {
                let mut abs_q = *v;
                for _ in 0..nls {
                    abs_q = abs_q.wrapping_shl(1).wrapping_add(dec.icdf(&LSB_ICDF, 8) as i32);
                }
                *v = abs_q;
            }
            sum_pulses[i] |= nls << 5;
        }
    }
    // Signs
    let icdf_base = 7 * (quant_offset_type + (signal_type << 1)).clamp(0, 5) as usize;
    let blocks = (frame_length + 8) >> 4;
    for i in 0..blocks.min(20) {
        let p = sum_pulses[i];
        if p > 0 {
            let icdf = [SIGN_ICDF[icdf_base + (p & 0x1F).min(6) as usize], 0];
            for v in pulses[i * 16..i * 16 + 16].iter_mut() {
                if *v > 0 && dec.icdf(&icdf, 8) == 0 {
                    *v = -*v;
                }
            }
        }
    }
}

fn gains_dequant(gains: &mut [i32; 4], ind: &[i8; 4], prev_ind: &mut i32, conditional: bool, nb_subfr: usize) {
    const N_LEVELS: i32 = 64;
    const OFFSET: i32 = (2 * 128) / 6 + 16 * 128;
    const INV_SCALE_Q16: i32 = (65536 * (((88 - 2) * 128) / 6)) / (N_LEVELS - 1);
    for k in 0..nb_subfr {
        if k == 0 && !conditional {
            *prev_ind = i32::from(ind[k]).max(*prev_ind - 16);
        } else {
            let ind_tmp = i32::from(ind[k]) - 4;
            let threshold = 2 * 36 - N_LEVELS + *prev_ind;
            if ind_tmp > threshold {
                *prev_ind += (ind_tmp << 1) - threshold;
            } else {
                *prev_ind += ind_tmp;
            }
        }
        *prev_ind = (*prev_ind).clamp(0, N_LEVELS - 1);
        gains[k] = log2lin((smulwb(INV_SCALE_Q16, *prev_ind) + OFFSET).min(3967));
    }
}

fn decode_pitch(lag_index: i32, contour_index: i32, pitch_lags: &mut [i32; 4], fs_khz: i32, nb_subfr: usize) {
    let min_lag = 2 * fs_khz;
    let max_lag = 18 * fs_khz;
    let lag = min_lag + lag_index;
    let ci = contour_index.max(0) as usize;
    for (k, slot) in pitch_lags.iter_mut().enumerate().take(nb_subfr) {
        let offset = if fs_khz == 8 {
            if nb_subfr == 4 { CB_LAGS_STAGE2[k].get(ci) } else { CB_LAGS_STAGE2_10_MS[k.min(1)].get(ci) }
        } else if nb_subfr == 4 {
            CB_LAGS_STAGE3[k].get(ci)
        } else {
            CB_LAGS_STAGE3_10_MS[k.min(1)].get(ci)
        };
        *slot = (lag + i32::from(offset.copied().unwrap_or(0))).clamp(min_lag, max_lag);
    }
}

/// Turns the indices into gains, filters and pitch lags.
pub fn decode_parameters(st: &mut ChannelState, ctrl: &mut Control, cond_coding: i32) {
    let mut last = i32::from(st.last_gain_index);
    gains_dequant(&mut ctrl.gains_q16, &st.indices.gains_indices, &mut last, cond_coding == CODE_CONDITIONALLY, st.nb_subfr);
    st.last_gain_index = last as i8;
    let order = st.lpc_order;
    let mut nlsf = [0i16; 16];
    nlsf_decode(&mut nlsf, &st.indices.nlsf_indices, st.nlsf_cb);
    nlsf2a(&mut ctrl.pred_coef_q12[1][..order], &nlsf[..order]);
    if st.first_frame_after_reset {
        st.indices.nlsf_interp_coef_q2 = 4;
    }
    if st.indices.nlsf_interp_coef_q2 < 4 {
        let mut nlsf0 = [0i16; 16];
        for i in 0..order {
            let prev = i32::from(st.prev_nlsf_q15[i]);
            nlsf0[i] = (prev + ((st.indices.nlsf_interp_coef_q2 * (i32::from(nlsf[i]) - prev)) >> 2)) as i16;
        }
        nlsf2a(&mut ctrl.pred_coef_q12[0][..order], &nlsf0[..order]);
    } else {
        ctrl.pred_coef_q12[0] = ctrl.pred_coef_q12[1];
    }
    st.prev_nlsf_q15[..order].copy_from_slice(&nlsf[..order]);
    if st.loss_cnt != 0 {
        bwexpander(&mut ctrl.pred_coef_q12[0][..order], 63570);
        bwexpander(&mut ctrl.pred_coef_q12[1][..order], 63570);
    }
    if st.indices.signal_type == TYPE_VOICED {
        decode_pitch(st.indices.lag_index, st.indices.contour_index, &mut ctrl.pitch_l, st.fs_khz, st.nb_subfr);
        let cbk: &[[i8; 5]] = match st.indices.per_index {
            0 => &LTP_GAIN_VQ_0,
            1 => &LTP_GAIN_VQ_1,
            _ => &LTP_GAIN_VQ_2,
        };
        for k in 0..st.nb_subfr {
            let row = cbk.get(st.indices.ltp_index[k].max(0) as usize).copied().unwrap_or([0; 5]);
            for i in 0..LTP_ORDER {
                ctrl.ltp_coef_q14[k * LTP_ORDER + i] = (i32::from(row[i]) << 7) as i16;
            }
        }
        ctrl.ltp_scale_q14 = i32::from(LTP_SCALES_TABLE_Q14[st.indices.ltp_scale_index.clamp(0, 2) as usize]);
    } else {
        ctrl.pitch_l = [0; 4];
        ctrl.ltp_coef_q14 = [0; LTP_ORDER * 4];
        st.indices.per_index = 0;
        ctrl.ltp_scale_q14 = 0;
    }
}

/// Synthesis (`decode_core.c`): the excitation through the long-term and short-term predictors, into `xq`.
pub fn decode_core(st: &mut ChannelState, ctrl: &mut Control, xq: &mut [i16], pulses: &[i32; 320]) {
    const OFFSETS_Q10: [[i32; 2]; 2] = [[100, 240], [32, 100]];
    let frame_length = st.frame_length;
    let subfr_length = st.subfr_length;
    let ltp_mem_length = st.ltp_mem_length;
    let order = st.lpc_order;
    let offset_q10 = OFFSETS_Q10[(st.indices.signal_type >> 1).clamp(0, 1) as usize][st.indices.quant_offset_type.clamp(0, 1) as usize];
    let nlsf_interpolation = st.indices.nlsf_interp_coef_q2 < 4;
    let mut rand_seed = st.indices.seed;
    for i in 0..frame_length {
        rand_seed = rand(rand_seed);
        let mut e = pulses[i].wrapping_shl(14);
        if e > 0 {
            e -= QUANT_LEVEL_ADJUST_Q10 << 4;
        } else if e < 0 {
            e += QUANT_LEVEL_ADJUST_Q10 << 4;
        }
        e = e.wrapping_add(offset_q10 << 4);
        if rand_seed < 0 {
            e = e.wrapping_neg();
        }
        st.exc_q14[i] = e;
        rand_seed = rand_seed.wrapping_add(pulses[i]);
    }
    let mut s_lpc = [0i32; 80 + MAX_LPC_ORDER];
    s_lpc[..MAX_LPC_ORDER].copy_from_slice(&st.s_lpc_q14_buf);
    let mut s_ltp = vec![0i16; ltp_mem_length + frame_length];
    let mut s_ltp_q15 = vec![0i32; ltp_mem_length + frame_length];
    let mut res_q14 = [0i32; 80];
    let mut s_ltp_buf_idx = ltp_mem_length;
    let mut lag = 0i32;
    for k in 0..st.nb_subfr {
        let a_q12: [i16; MAX_LPC_ORDER] = ctrl.pred_coef_q12[k >> 1];
        let mut b_q14 = [0i16; LTP_ORDER];
        b_q14.copy_from_slice(&ctrl.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER]);
        let mut signal_type = st.indices.signal_type;
        let gain_q10 = ctrl.gains_q16[k] >> 6;
        let mut inv_gain_q31 = inverse32_varq(ctrl.gains_q16[k], 47);
        let gain_adj_q16 = if ctrl.gains_q16[k] != st.prev_gain_q16 {
            let adj = div32_varq(st.prev_gain_q16, ctrl.gains_q16[k], 16);
            for v in s_lpc.iter_mut().take(MAX_LPC_ORDER) {
                *v = smulww(adj, *v);
            }
            adj
        } else {
            1 << 16
        };
        st.prev_gain_q16 = ctrl.gains_q16[k];
        if st.loss_cnt != 0 && st.prev_signal_type == TYPE_VOICED && st.indices.signal_type != TYPE_VOICED && k < 2 {
            b_q14 = [0; LTP_ORDER];
            b_q14[LTP_ORDER / 2] = 4096;
            ctrl.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER].copy_from_slice(&b_q14);
            signal_type = TYPE_VOICED;
            ctrl.pitch_l[k] = st.lag_prev;
        }
        if signal_type == TYPE_VOICED {
            lag = ctrl.pitch_l[k];
            let lag_u = lag.max(0) as usize;
            if k == 0 || (k == 2 && nlsf_interpolation) {
                let start_idx = ltp_mem_length as isize - lag_u as isize - order as isize - (LTP_ORDER / 2) as isize;
                if start_idx > 0 {
                    let start_idx = start_idx as usize;
                    if k == 2 {
                        st.out_buf[ltp_mem_length..ltp_mem_length + 2 * subfr_length].copy_from_slice(&xq[..2 * subfr_length]);
                    }
                    let src_from = start_idx + k * subfr_length;
                    let len = ltp_mem_length - start_idx;
                    if let Some(src) = st.out_buf.get(src_from..src_from + len) {
                        lpc_analysis_filter(&mut s_ltp[start_idx..start_idx + len], src, &a_q12[..order], len);
                    }
                }
                if k == 0 {
                    inv_gain_q31 = smulwb(inv_gain_q31, ctrl.ltp_scale_q14).wrapping_shl(2);
                }
                for i in 0..(lag_u + LTP_ORDER / 2).min(ltp_mem_length).min(s_ltp_buf_idx) {
                    s_ltp_q15[s_ltp_buf_idx - i - 1] = smulwb(inv_gain_q31, i32::from(s_ltp[ltp_mem_length - i - 1]));
                }
            } else if gain_adj_q16 != 1 << 16 {
                for i in 0..(lag_u + LTP_ORDER / 2).min(s_ltp_buf_idx) {
                    let p = s_ltp_buf_idx - i - 1;
                    s_ltp_q15[p] = smulww(gain_adj_q16, s_ltp_q15[p]);
                }
            }
        }
        let exc = &st.exc_q14[k * subfr_length..(k + 1) * subfr_length];
        if signal_type == TYPE_VOICED {
            let lag_u = lag.max(0) as usize;
            for i in 0..subfr_length {
                let base = (s_ltp_buf_idx + LTP_ORDER / 2).wrapping_sub(lag_u);
                let at = |o: usize| s_ltp_q15.get(base.wrapping_sub(o)).copied().unwrap_or(0);
                let mut pred = 2;
                for (o, &b) in b_q14.iter().enumerate() {
                    pred = smlawb(pred, at(o), i32::from(b));
                }
                res_q14[i] = exc[i].wrapping_add(pred.wrapping_shl(1));
                if let Some(slot) = s_ltp_q15.get_mut(s_ltp_buf_idx) {
                    *slot = res_q14[i].wrapping_shl(1);
                }
                s_ltp_buf_idx += 1;
            }
        } else {
            res_q14[..subfr_length].copy_from_slice(exc);
        }
        for i in 0..subfr_length {
            let mut pred = (order >> 1) as i32;
            for j in 0..order {
                pred = smlawb(pred, s_lpc[MAX_LPC_ORDER + i - j - 1], i32::from(a_q12[j]));
            }
            // (saturating, as libopus does, so a prediction too loud to fit stays loud rather than flipping sign)
            s_lpc[MAX_LPC_ORDER + i] = res_q14[i].saturating_add(lshift_sat32(pred, 4));
            xq[k * subfr_length + i] = sat16(rshift_round(smulww(s_lpc[MAX_LPC_ORDER + i], gain_q10), 8)) as i16;
        }
        s_lpc.copy_within(subfr_length..subfr_length + MAX_LPC_ORDER, 0);
    }
    st.s_lpc_q14_buf.copy_from_slice(&s_lpc[..MAX_LPC_ORDER]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gains_follow_their_indices() {
        let mut g = [0; 4];
        let mut prev = 10;
        // an independent first gain of 30, then deltas of 0 (index 4), +1 (5) and -4 (0)
        gains_dequant(&mut g, &[30, 4, 5, 0], &mut prev, false, 4);
        assert_eq!(prev, 27);
        assert!(g[0] == g[1] && g[2] > g[1] && g[3] < g[2]);
        // the first gain can't drop more than 16 steps
        let mut prev = 50;
        gains_dequant(&mut g, &[0, 4, 4, 4], &mut prev, false, 1);
        assert_eq!(prev, 34);
    }

    #[test]
    fn a_prediction_too_loud_to_fit_saturates() {
        // A filter predicting each sample as about eight times the last, over a history at the top of the range: the
        // sum doesn't fit in 32 bits, and comes out as loud as it can, not wrapped round to something small
        let mut st = ChannelState::new();
        st.nb_subfr = 4;
        st.set_fs(16, 48000);
        st.s_lpc_q14_buf = [i32::MAX; MAX_LPC_ORDER];
        st.indices.nlsf_interp_coef_q2 = 4;
        let mut ctrl = Control { gains_q16: [1 << 16; 4], ..Control::default() };
        ctrl.pred_coef_q12[0][0] = i16::MAX;
        ctrl.pred_coef_q12[1][0] = i16::MAX;
        let mut xq = [0i16; 320];
        decode_core(&mut st, &mut ctrl, &mut xq, &[0; 320]);
        assert_eq!(xq[0], i16::MAX);
    }

    #[test]
    fn pitch_lags_stay_in_range() {
        let mut lags = [0; 4];
        for fs in [8, 12, 16] {
            for nb in [2, 4] {
                for contour in [0, 2, 33] {
                    decode_pitch(1000, contour, &mut lags, fs, nb);
                    assert!(lags[..nb].iter().all(|&l| l == 18 * fs), "{lags:?}");
                    decode_pitch(0, contour, &mut lags, fs, nb);
                    assert!(lags[..nb].iter().all(|&l| (2 * fs..=18 * fs).contains(&l)));
                }
            }
        }
    }

    #[test]
    fn pulses_add_up_and_noise_never_panics() {
        let mut seed = 99u32;
        for round in 0..200 {
            let bytes: Vec<u8> = (0..64).map(|_| {
                seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                (seed >> 16) as u8
            }).collect();
            let mut dec = RangeDecoder::new(&bytes);
            let mut pulses = [0; 320];
            let len = [80, 120, 160, 240, 320][round % 5];
            decode_pulses(&mut dec, &mut pulses, (round % 3) as i32, (round % 2) as i32, len);
            assert!(pulses[len.div_ceil(16) * 16..].iter().all(|&p| p == 0));
        }
    }

    #[test]
    fn a_shell_split_puts_every_pulse_somewhere() {
        let bytes = [0x5Au8; 32];
        let mut dec = RangeDecoder::new(&bytes);
        let mut out = [0; 16];
        shell_decoder(&mut out, &mut dec, 9);
        assert_eq!(out.iter().sum::<i32>(), 9);
        assert!(out.iter().all(|&p| p >= 0));
    }
}
