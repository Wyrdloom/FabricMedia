//! SILK's packet loss concealment and comfort noise (`PLC.c`, `CNG.c`): each good frame leaves its pitch, long-term
//! filter, LPC filter and gains for concealment; a lost frame repeats the pitch with fading gain and noise from the
//! last excitation; the first good frame after a loss fades its energy in. Comfort noise tracks the background during
//! silence and is added to concealed frames.

use super::frame::Control;
use super::lpc::{bwexpander, lpc_analysis_filter, lpc_inverse_pred_gain, nlsf2a};
use super::macros::{
    clz32, inverse32_varq, lshift_sat32, rand, rshift_round, sat16, smlawb, smulbb, smulwb, smulww, sqrt_approx, sum_sqr_shift,
};
use super::{ChannelState, LTP_ORDER, MAX_LPC_ORDER, TYPE_NO_VOICE_ACTIVITY, TYPE_VOICED};

const HARM_ATT_Q15: [i32; 2] = [32440, 31130];
const PLC_RAND_ATTENUATE_V_Q15: [i32; 2] = [31130, 26214];
const PLC_RAND_ATTENUATE_UV_Q15: [i32; 2] = [32440, 29491];
const V_PITCH_GAIN_START_MIN_Q14: i32 = 11469;
const V_PITCH_GAIN_START_MAX_Q14: i32 = 15565;
const RAND_BUF_SIZE: usize = 128;

/// What concealment keeps from the last good frame (`silk_PLC_struct`).
#[derive(Clone, Debug, Default)]
pub struct PlcState {
    pub pitch_l_q8: i32,
    pub ltp_coef_q14: [i16; LTP_ORDER],
    pub prev_lpc_q12: [i16; MAX_LPC_ORDER],
    pub last_frame_lost: bool,
    pub rand_seed: i32,
    pub rand_scale_q14: i32,
    pub conc_energy: i32,
    pub conc_energy_shift: i32,
    pub prev_ltp_scale_q14: i32,
    pub prev_gain_q16: [i32; 2],
    pub fs_khz: i32,
    pub nb_subfr: usize,
    pub subfr_length: usize,
}

/// Comfort noise state (`silk_CNG_struct`).
#[derive(Clone, Debug)]
pub struct CngState {
    pub exc_buf_q14: [i32; 320],
    pub smth_nlsf_q15: [i16; MAX_LPC_ORDER],
    pub synth_state: [i32; MAX_LPC_ORDER],
    pub smth_gain_q16: i32,
    pub rand_seed: i32,
    pub fs_khz: i32,
}

impl Default for CngState {
    fn default() -> CngState {
        CngState { exc_buf_q14: [0; 320], smth_nlsf_q15: [0; MAX_LPC_ORDER], synth_state: [0; MAX_LPC_ORDER], smth_gain_q16: 0, rand_seed: 0, fs_khz: 0 }
    }
}

pub fn plc_reset(st: &mut ChannelState) {
    st.plc.pitch_l_q8 = (st.frame_length as i32) << 7;
    st.plc.prev_gain_q16 = [1 << 16, 1 << 16];
    st.plc.subfr_length = 20;
    st.plc.nb_subfr = 2;
}

/// After a good frame, `lost` false: keeps what concealment needs. For a lost frame: fills `frame`.
pub fn plc(st: &mut ChannelState, ctrl: &mut Control, frame: &mut [i16], lost: bool) {
    if st.fs_khz != st.plc.fs_khz {
        plc_reset(st);
        st.plc.fs_khz = st.fs_khz;
    }
    if lost {
        conceal(st, ctrl, frame);
        st.loss_cnt += 1;
    } else {
        update(st, ctrl);
    }
}

fn update(st: &mut ChannelState, ctrl: &Control) {
    let nb = st.nb_subfr;
    st.prev_signal_type = st.indices.signal_type;
    let mut ltp_gain_q14 = 0i32;
    let plc = &mut st.plc;
    if st.indices.signal_type == TYPE_VOICED {
        let mut j = 0;
        while (j * st.subfr_length) < ctrl.pitch_l[nb - 1].max(0) as usize {
            if j == nb {
                break;
            }
            let row = &ctrl.ltp_coef_q14[(nb - 1 - j) * LTP_ORDER..(nb - j) * LTP_ORDER];
            let temp: i32 = row.iter().map(|&v| i32::from(v)).sum();
            if temp > ltp_gain_q14 {
                ltp_gain_q14 = temp;
                plc.ltp_coef_q14.copy_from_slice(row);
                plc.pitch_l_q8 = ctrl.pitch_l[nb - 1 - j] << 8;
            }
            j += 1;
        }
        plc.ltp_coef_q14 = [0; LTP_ORDER];
        plc.ltp_coef_q14[LTP_ORDER / 2] = ltp_gain_q14 as i16;
        if ltp_gain_q14 < V_PITCH_GAIN_START_MIN_Q14 {
            let scale_q10 = (V_PITCH_GAIN_START_MIN_Q14 << 10) / ltp_gain_q14.max(1);
            for v in plc.ltp_coef_q14.iter_mut() {
                *v = (smulbb(i32::from(*v), scale_q10) >> 10) as i16;
            }
        } else if ltp_gain_q14 > V_PITCH_GAIN_START_MAX_Q14 {
            let scale_q14 = (V_PITCH_GAIN_START_MAX_Q14 << 14) / ltp_gain_q14.max(1);
            for v in plc.ltp_coef_q14.iter_mut() {
                *v = (smulbb(i32::from(*v), scale_q14) >> 14) as i16;
            }
        }
    } else {
        plc.pitch_l_q8 = (st.fs_khz * 18) << 8;
        plc.ltp_coef_q14 = [0; LTP_ORDER];
    }
    plc.prev_lpc_q12 = ctrl.pred_coef_q12[1];
    plc.prev_ltp_scale_q14 = ctrl.ltp_scale_q14;
    plc.prev_gain_q16 = [ctrl.gains_q16[nb - 2], ctrl.gains_q16[nb - 1]];
    plc.subfr_length = st.subfr_length;
    plc.nb_subfr = nb;
}

fn conceal(st: &mut ChannelState, ctrl: &mut Control, frame: &mut [i16]) {
    let order = st.lpc_order;
    let ltp_mem_length = st.ltp_mem_length;
    let frame_length = st.frame_length;
    let prev_gain_q10 = [st.plc.prev_gain_q16[0] >> 6, st.plc.prev_gain_q16[1] >> 6];
    if st.first_frame_after_reset {
        st.plc.prev_lpc_q12 = [0; MAX_LPC_ORDER];
    }
    let psub = st.plc.subfr_length.min(80);
    let pnb = st.plc.nb_subfr.clamp(2, 4);
    let mut exc_buf = [0i16; 160];
    for k in 0..2 {
        for i in 0..psub {
            let e = st.exc_q14.get(i + (k + pnb - 2) * psub).copied().unwrap_or(0);
            exc_buf[k * psub + i] = sat16(smulww(e, prev_gain_q10[k]) >> 8) as i16;
        }
    }
    let (energy1, shift1) = sum_sqr_shift(&exc_buf[..psub]);
    let (energy2, shift2) = sum_sqr_shift(&exc_buf[psub..2 * psub]);
    let rand_start = if (energy1 >> shift2) < (energy2 >> shift1) {
        ((pnb - 1) * psub).saturating_sub(RAND_BUF_SIZE)
    } else {
        (pnb * psub).saturating_sub(RAND_BUF_SIZE)
    };
    let mut b_q14 = st.plc.ltp_coef_q14;
    let mut rand_scale_q14 = st.plc.rand_scale_q14;
    let att = (st.loss_cnt.max(0) as usize).min(1);
    let harm_gain_q15 = HARM_ATT_Q15[att];
    let mut rand_gain_q15 =
        if st.prev_signal_type == TYPE_VOICED { PLC_RAND_ATTENUATE_V_Q15[att] } else { PLC_RAND_ATTENUATE_UV_Q15[att] };
    bwexpander(&mut st.plc.prev_lpc_q12[..order], 64881);
    let a_q12 = st.plc.prev_lpc_q12;
    if st.loss_cnt == 0 {
        rand_scale_q14 = 1 << 14;
        if st.prev_signal_type == TYPE_VOICED {
            for &b in &b_q14 {
                rand_scale_q14 -= i32::from(b);
            }
            rand_scale_q14 = rand_scale_q14.max(3277);
            rand_scale_q14 = smulbb(rand_scale_q14, st.plc.prev_ltp_scale_q14) >> 14;
        } else {
            let inv_gain_q30 = lpc_inverse_pred_gain(&st.plc.prev_lpc_q12[..order]);
            let mut down_scale_q30 = ((1 << 30) >> 3).min(inv_gain_q30);
            down_scale_q30 = ((1 << 30) >> 8).max(down_scale_q30);
            down_scale_q30 <<= 3;
            rand_gain_q15 = smulwb(down_scale_q30, rand_gain_q15) >> 14;
        }
    }
    let mut rand_seed = st.plc.rand_seed;
    let mut lag = rshift_round(st.plc.pitch_l_q8, 8).max(0) as usize;
    let mut s_ltp_buf_idx = ltp_mem_length;
    let idx = ltp_mem_length as isize - lag as isize - order as isize - (LTP_ORDER / 2) as isize;
    let mut s_ltp = vec![0i16; ltp_mem_length];
    let mut s_ltp_q14 = vec![0i32; ltp_mem_length + frame_length];
    if idx > 0 {
        let idx = idx as usize;
        let len = ltp_mem_length - idx;
        lpc_analysis_filter(&mut s_ltp[idx..], &st.out_buf[idx..idx + len], &a_q12[..order], len);
        let inv_gain_q30 = inverse32_varq(st.plc.prev_gain_q16[1], 46).min(i32::MAX >> 1);
        for i in idx + order..ltp_mem_length {
            s_ltp_q14[i] = smulwb(inv_gain_q30, i32::from(s_ltp[i]));
        }
    }
    for _ in 0..st.nb_subfr {
        for _ in 0..st.subfr_length {
            let base = (s_ltp_buf_idx + LTP_ORDER / 2).wrapping_sub(lag);
            let at = |o: usize| s_ltp_q14.get(base.wrapping_sub(o)).copied().unwrap_or(0);
            let mut pred = 2;
            for (o, &b) in b_q14.iter().enumerate() {
                pred = smlawb(pred, at(o), i32::from(b));
            }
            rand_seed = rand(rand_seed);
            let ridx = ((rand_seed >> 25) as usize) & (RAND_BUF_SIZE - 1);
            let r = st.exc_q14.get(rand_start + ridx).copied().unwrap_or(0);
            if let Some(slot) = s_ltp_q14.get_mut(s_ltp_buf_idx) {
                *slot = smlawb(pred, r, rand_scale_q14).wrapping_shl(2);
            }
            s_ltp_buf_idx += 1;
        }
        for b in b_q14.iter_mut() {
            *b = (smulbb(harm_gain_q15, i32::from(*b)) >> 15) as i16;
        }
        rand_scale_q14 = smulbb(rand_scale_q14, rand_gain_q15) >> 15;
        st.plc.pitch_l_q8 = smlawb(st.plc.pitch_l_q8, st.plc.pitch_l_q8, 655);
        st.plc.pitch_l_q8 = st.plc.pitch_l_q8.min((18 * st.fs_khz) << 8);
        lag = rshift_round(st.plc.pitch_l_q8, 8).max(0) as usize;
    }
    // LPC synthesis, over the long-term output (which starts MAX_LPC_ORDER before the frame)
    let base = ltp_mem_length - MAX_LPC_ORDER;
    s_ltp_q14[base..ltp_mem_length].copy_from_slice(&st.s_lpc_q14_buf);
    for i in 0..frame_length {
        let mut pred = (order >> 1) as i32;
        for j in 0..order {
            pred = smlawb(pred, s_ltp_q14[base + MAX_LPC_ORDER + i - j - 1], i32::from(a_q12[j]));
        }
        let p = base + MAX_LPC_ORDER + i;
        // (saturating, as in decoding)
        s_ltp_q14[p] = s_ltp_q14[p].saturating_add(lshift_sat32(pred, 4));
        if let Some(o) = frame.get_mut(i) {
            *o = sat16(rshift_round(smulww(s_ltp_q14[p], prev_gain_q10[1]), 8)) as i16;
        }
    }
    st.s_lpc_q14_buf.copy_from_slice(&s_ltp_q14[base + frame_length..base + frame_length + MAX_LPC_ORDER]);
    st.plc.rand_seed = rand_seed;
    st.plc.rand_scale_q14 = rand_scale_q14;
    ctrl.pitch_l = [lag as i32; 4];
}

/// Fades in a good frame's energy after concealment.
pub fn glue_frames(st: &mut ChannelState, frame: &mut [i16]) {
    let plc = &mut st.plc;
    if st.loss_cnt != 0 {
        (plc.conc_energy, plc.conc_energy_shift) = sum_sqr_shift(frame);
        plc.last_frame_lost = true;
        return;
    }
    if plc.last_frame_lost {
        let (mut energy, energy_shift) = sum_sqr_shift(frame);
        if energy_shift > plc.conc_energy_shift {
            plc.conc_energy >>= (energy_shift - plc.conc_energy_shift).min(31);
        } else if energy_shift < plc.conc_energy_shift {
            energy >>= (plc.conc_energy_shift - energy_shift).min(31);
        }
        if energy > plc.conc_energy {
            let lz = clz32(plc.conc_energy) - 1;
            plc.conc_energy = plc.conc_energy.wrapping_shl(lz.max(0) as u32);
            energy >>= (24 - lz).clamp(0, 31);
            let frac_q24 = plc.conc_energy / energy.max(1);
            let mut gain_q16 = sqrt_approx(frac_q24).wrapping_shl(4);
            let mut slope_q16 = ((1 << 16) - gain_q16) / (frame.len().max(1) as i32);
            slope_q16 = slope_q16.wrapping_shl(2);
            for v in frame.iter_mut() {
                *v = smulwb(gain_q16, i32::from(*v)) as i16;
                gain_q16 = gain_q16.wrapping_add(slope_q16);
                if gain_q16 > 1 << 16 {
                    break;
                }
            }
        }
    }
    plc.last_frame_lost = false;
}

pub fn cng_reset(st: &mut ChannelState) {
    let order = st.lpc_order;
    let step = i32::from(i16::MAX) / (order as i32 + 1);
    let mut acc = 0;
    for v in st.cng.smth_nlsf_q15.iter_mut().take(order) {
        acc += step;
        *v = acc as i16;
    }
    st.cng.smth_gain_q16 = 0;
    st.cng.rand_seed = 3176576;
}

/// Tracks the background during silence, and adds comfort noise to concealed frames.
pub fn cng(st: &mut ChannelState, ctrl: &Control, frame: &mut [i16]) {
    let order = st.lpc_order;
    if st.fs_khz != st.cng.fs_khz {
        cng_reset(st);
        st.cng.fs_khz = st.fs_khz;
    }
    let sub = st.subfr_length;
    if st.loss_cnt == 0 && st.prev_signal_type == TYPE_NO_VOICE_ACTIVITY {
        for i in 0..order {
            let v = i32::from(st.cng.smth_nlsf_q15[i]);
            st.cng.smth_nlsf_q15[i] = (v + smulwb(i32::from(st.prev_nlsf_q15[i]) - v, 16348)) as i16;
        }
        let mut max_gain = 0;
        let mut subfr = 0;
        for (i, &g) in ctrl.gains_q16.iter().enumerate().take(st.nb_subfr) {
            if g > max_gain {
                max_gain = g;
                subfr = i;
            }
        }
        let keep = (st.nb_subfr - 1) * sub;
        st.cng.exc_buf_q14.copy_within(0..keep, sub);
        st.cng.exc_buf_q14[..sub].copy_from_slice(&st.exc_q14[subfr * sub..(subfr + 1) * sub]);
        for &g in ctrl.gains_q16.iter().take(st.nb_subfr) {
            st.cng.smth_gain_q16 = st.cng.smth_gain_q16.wrapping_add(smulwb(g.wrapping_sub(st.cng.smth_gain_q16), 4634));
        }
    }
    if st.loss_cnt != 0 {
        let length = frame.len();
        let mut sig = vec![0i32; length + MAX_LPC_ORDER];
        let mut exc_mask = 255usize;
        while exc_mask > length {
            exc_mask >>= 1;
        }
        let mut seed = st.cng.rand_seed;
        for v in sig[MAX_LPC_ORDER..].iter_mut() {
            seed = rand(seed);
            let idx = ((seed >> 24) as usize) & exc_mask;
            *v = sat16(smulww(st.cng.exc_buf_q14[idx], st.cng.smth_gain_q16 >> 4));
        }
        st.cng.rand_seed = seed;
        let mut a_q12 = [0i16; MAX_LPC_ORDER];
        let nlsf = st.cng.smth_nlsf_q15;
        nlsf2a(&mut a_q12[..order], &nlsf[..order]);
        sig[..MAX_LPC_ORDER].copy_from_slice(&st.cng.synth_state);
        for i in 0..length {
            let mut sum = (order >> 1) as i32;
            for j in 0..order {
                sum = smlawb(sum, sig[MAX_LPC_ORDER + i - j - 1], i32::from(a_q12[j]));
            }
            sig[MAX_LPC_ORDER + i] = sig[MAX_LPC_ORDER + i].wrapping_add(sum.wrapping_shl(4));
            frame[i] = (i32::from(frame[i]) + rshift_round(sum, 6)).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        }
        st.cng.synth_state.copy_from_slice(&sig[length..length + MAX_LPC_ORDER]);
    } else {
        st.cng.synth_state[..order].iter_mut().for_each(|v| *v = 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> ChannelState {
        let mut st = ChannelState::new();
        st.nb_subfr = 4;
        st.set_fs(16, 48000);
        st
    }

    /// A good voiced frame's parameters: a 100-sample pitch, a fair long-term gain, and a gain of 1000.
    fn voiced(st: &mut ChannelState) -> Control {
        let mut ctrl = Control { pitch_l: [100; 4], gains_q16: [1000 << 16; 4], ltp_scale_q14: 15565, ..Control::default() };
        for k in 0..4 {
            ctrl.ltp_coef_q14[k * LTP_ORDER + 2] = 8000;
        }
        st.indices.signal_type = TYPE_VOICED;
        for (i, v) in st.exc_q14.iter_mut().enumerate() {
            *v = if i % 100 == 0 { 20000 << 4 } else { ((i * 37 % 200) as i32 - 100) << 4 };
        }
        for (i, v) in st.out_buf.iter_mut().enumerate() {
            *v = if i % 100 < 5 { 8000 } else { (i % 7) as i16 * 50 };
        }
        ctrl
    }

    #[test]
    fn a_good_frame_leaves_what_concealment_needs() {
        let mut st = state();
        let mut ctrl = voiced(&mut st);
        plc(&mut st, &mut ctrl, &mut [0; 320], false);
        assert_eq!(st.plc.pitch_l_q8, 100 << 8);
        // the strongest subframe's taps, summed into the middle one, and raised to a gain of 0.7 (11469 in Q14)
        let middle = st.plc.ltp_coef_q14[2];
        assert!((11400..=11469).contains(&middle), "{middle}");
        assert_eq!(st.plc.ltp_coef_q14.iter().filter(|&&v| v != 0).count(), 1);
        assert_eq!(st.plc.prev_gain_q16, [1000 << 16, 1000 << 16]);
        assert_eq!(st.prev_signal_type, TYPE_VOICED);
    }

    #[test]
    fn concealment_continues_the_pitch_and_fades() {
        let mut st = state();
        let mut ctrl = voiced(&mut st);
        plc(&mut st, &mut ctrl, &mut [0; 320], false);
        let mut energies = Vec::new();
        let bytes = [0u8; 4];
        let mut dec = crate::range::RangeDecoder::new(&bytes);
        for _ in 0..6 {
            let mut frame = [0i16; 320];
            st.decode_frame(&mut dec, &mut frame, super::super::Lost::Packet, 0);
            assert!((100..=288).contains(&st.lag_prev));
            energies.push(frame.iter().map(|&v| i64::from(v) * i64::from(v)).sum::<i64>());
        }
        assert_eq!(st.loss_cnt, 6);
        assert!(energies[0] > 0, "{energies:?}");
        assert!(energies[5] < energies[0], "{energies:?}");
    }

    #[test]
    fn a_concealed_prediction_too_loud_to_fit_saturates() {
        let mut st = state();
        st.first_frame_after_reset = false;
        st.plc.prev_lpc_q12[0] = i16::MAX;
        st.s_lpc_q14_buf = [i32::MAX; MAX_LPC_ORDER];
        let mut frame = [0i16; 320];
        conceal(&mut st, &mut Control::default(), &mut frame);
        assert_eq!(frame[0], i16::MAX);
    }

    #[test]
    fn the_first_frame_after_a_loss_fades_in() {
        let mut st = state();
        st.loss_cnt = 1;
        let mut quiet = [10i16; 320];
        glue_frames(&mut st, &mut quiet);
        assert!(st.plc.last_frame_lost);
        st.loss_cnt = 0;
        let mut loud = [10000i16; 320];
        glue_frames(&mut st, &mut loud);
        assert!(!st.plc.last_frame_lost);
        assert!(loud[0] < 1000, "{}", loud[0]);
        assert_eq!(loud[319], 10000);
    }

    #[test]
    fn comfort_noise_is_added_only_to_lost_frames() {
        let mut st = state();
        st.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
        for (i, v) in st.exc_q14.iter_mut().enumerate() {
            *v = ((i * 7919 % 2000) as i32 - 1000) << 6;
        }
        let ctrl = Control { gains_q16: [500 << 16; 4], ..Control::default() };
        // silence decoded well: the noise's level is learnt, nothing added
        let mut frame = [0i16; 320];
        for _ in 0..10 {
            cng(&mut st, &ctrl, &mut frame);
        }
        assert!(frame.iter().all(|&v| v == 0));
        assert!(st.cng.smth_gain_q16 > 0);
        // a lost frame gets noise
        st.loss_cnt = 1;
        cng(&mut st, &ctrl, &mut frame);
        assert!(frame.iter().any(|&v| v != 0));
    }
}
