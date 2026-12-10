//! The SILK layer (RFC 6716 section 4.2; `dec_API.c` and what it calls), in fixed point as the reference decodes it:
//! per Opus frame, one to three 10 or 20 ms SILK frames per channel (mid and side for stereo), with their LBRR
//! (redundancy) data skipped, or decoded in place of a lost packet's frames, decoded at 8, 12 or 16 kHz, turned from
//! mid/side to left/right, and resampled to the decoder's rate (8, 12, 16, 24 or 48 kHz).

mod frame;
mod lpc;
mod macros;
mod plc;
mod resampler;
pub(crate) mod tables;

use crate::range::RangeDecoder;
use frame::{CODE_CONDITIONALLY, CODE_INDEPENDENTLY, CODE_INDEPENDENTLY_NO_LTP_SCALING, Control};
use lpc::NlsfCodebook;
use macros::{rshift_round, sat16, smlabb, smlawb, smulwb};
use resampler::Resampler;
use tables::*;

pub const MAX_LPC_ORDER: usize = 16;
pub const LTP_ORDER: usize = 5;
pub const TYPE_NO_VOICE_ACTIVITY: i32 = 0;
pub const TYPE_VOICED: i32 = 2;
const MAX_FRAMES_PER_PACKET: usize = 3;

/// A frame's quantization indices (`SideInfoIndices`).
#[derive(Clone, Debug, Default)]
pub struct Indices {
    pub gains_indices: [i8; 4],
    pub ltp_index: [i8; 4],
    pub nlsf_indices: [i8; 17],
    pub lag_index: i32,
    pub contour_index: i32,
    pub signal_type: i32,
    pub quant_offset_type: i32,
    pub nlsf_interp_coef_q2: i32,
    pub per_index: i32,
    pub ltp_scale_index: i32,
    pub seed: i32,
}

/// One channel's decoder state (`silk_decoder_state`).
#[derive(Clone, Debug)]
pub struct ChannelState {
    pub prev_gain_q16: i32,
    pub exc_q14: [i32; 320],
    pub s_lpc_q14_buf: [i32; MAX_LPC_ORDER],
    pub out_buf: [i16; 480],
    pub lag_prev: i32,
    pub last_gain_index: i8,
    pub fs_khz: i32,
    /// The rate resampled to.
    fs_api: i32,
    pub nb_subfr: usize,
    pub frame_length: usize,
    pub subfr_length: usize,
    pub ltp_mem_length: usize,
    pub lpc_order: usize,
    pub prev_nlsf_q15: [i16; MAX_LPC_ORDER],
    pub first_frame_after_reset: bool,
    pub pitch_lag_low_bits_icdf: &'static [u8],
    pub pitch_contour_icdf: &'static [u8],
    pub n_frames_decoded: usize,
    pub n_frames_per_packet: usize,
    pub ec_prev_signal_type: i32,
    pub ec_prev_lag_index: i32,
    pub vad_flags: [bool; MAX_FRAMES_PER_PACKET],
    pub lbrr_flag: bool,
    pub lbrr_flags: [bool; MAX_FRAMES_PER_PACKET],
    resampler: Resampler,
    pub nlsf_cb: &'static NlsfCodebook,
    pub indices: Indices,
    pub cng: plc::CngState,
    pub loss_cnt: i32,
    pub prev_signal_type: i32,
    pub plc: plc::PlcState,
}

impl ChannelState {
    fn new() -> ChannelState {
        let mut st = ChannelState {
            prev_gain_q16: 65536,
            exc_q14: [0; 320],
            s_lpc_q14_buf: [0; MAX_LPC_ORDER],
            out_buf: [0; 480],
            lag_prev: 0,
            last_gain_index: 0,
            fs_khz: 0,
            fs_api: 0,
            nb_subfr: 0,
            frame_length: 0,
            subfr_length: 0,
            ltp_mem_length: 0,
            lpc_order: 0,
            prev_nlsf_q15: [0; MAX_LPC_ORDER],
            first_frame_after_reset: true,
            pitch_lag_low_bits_icdf: &UNIFORM4_ICDF,
            pitch_contour_icdf: &PITCH_CONTOUR_NB_ICDF,
            n_frames_decoded: 0,
            n_frames_per_packet: 0,
            ec_prev_signal_type: 0,
            ec_prev_lag_index: 0,
            vad_flags: [false; MAX_FRAMES_PER_PACKET],
            lbrr_flag: false,
            lbrr_flags: [false; MAX_FRAMES_PER_PACKET],
            resampler: Resampler::default(),
            nlsf_cb: &lpc::NLSF_CB_NB_MB,
            indices: Indices::default(),
            cng: plc::CngState::default(),
            loss_cnt: 0,
            prev_signal_type: 0,
            plc: plc::PlcState::default(),
        };
        plc::cng_reset(&mut st);
        plc::plc_reset(&mut st);
        st
    }

    /// Sets the internal rate (8, 12 or 16 kHz), the rate resampled to, and frame size (`decoder_set_fs.c`).
    fn set_fs(&mut self, fs_khz: i32, fs_api: i32) {
        self.subfr_length = 5 * fs_khz as usize;
        let frame_length = self.nb_subfr * self.subfr_length;
        if self.fs_khz != fs_khz || self.fs_api != fs_api {
            self.resampler = Resampler::new(fs_khz * 1000, fs_api);
            self.fs_api = fs_api;
        }
        if self.fs_khz != fs_khz || frame_length != self.frame_length {
            self.pitch_contour_icdf = match (fs_khz == 8, self.nb_subfr == 4) {
                (true, true) => &PITCH_CONTOUR_NB_ICDF,
                (true, false) => &PITCH_CONTOUR_10_MS_NB_ICDF,
                (false, true) => &PITCH_CONTOUR_ICDF,
                (false, false) => &PITCH_CONTOUR_10_MS_ICDF,
            };
            if self.fs_khz != fs_khz {
                self.ltp_mem_length = 20 * fs_khz as usize;
                if fs_khz == 16 {
                    self.lpc_order = 16;
                    self.nlsf_cb = &lpc::NLSF_CB_WB;
                } else {
                    self.lpc_order = 10;
                    self.nlsf_cb = &lpc::NLSF_CB_NB_MB;
                }
                self.pitch_lag_low_bits_icdf = match fs_khz {
                    16 => &UNIFORM8_ICDF,
                    12 => &UNIFORM6_ICDF,
                    _ => &UNIFORM4_ICDF,
                };
                self.first_frame_after_reset = true;
                self.lag_prev = 100;
                self.last_gain_index = 10;
                self.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
                self.out_buf = [0; 480];
                self.s_lpc_q14_buf = [0; MAX_LPC_ORDER];
            }
            self.fs_khz = fs_khz;
            self.frame_length = frame_length;
        }
    }

    /// Decodes one frame into `out`, or its LBRR copy (with `Lost::Fec`, where it has one), or conceals it
    /// (`decode_frame.c`).
    fn decode_frame(&mut self, dec: &mut RangeDecoder, out: &mut [i16], lost: Lost, cond_coding: i32) -> usize {
        let mut ctrl = Control::default();
        let mut l = self.frame_length;
        let coded = match lost {
            Lost::No => true,
            Lost::Fec => self.lbrr_flags.get(self.n_frames_decoded).copied().unwrap_or(false),
            Lost::Packet => false,
        };
        if coded {
            frame::decode_indices(self, dec, self.n_frames_decoded, lost == Lost::Fec, cond_coding);
            let mut pulses = [0i32; 320];
            frame::decode_pulses(dec, &mut pulses, self.indices.signal_type, self.indices.quant_offset_type, self.frame_length);
            frame::decode_parameters(self, &mut ctrl, cond_coding);
            l = self.frame_length;
            frame::decode_core(self, &mut ctrl, &mut out[..l], &pulses);
            plc::plc(self, &mut ctrl, &mut out[..l], false);
            self.loss_cnt = 0;
            self.prev_signal_type = self.indices.signal_type;
            self.first_frame_after_reset = false;
        } else {
            plc::plc(self, &mut ctrl, &mut out[..l], true);
        }
        let mv_len = self.ltp_mem_length - self.frame_length;
        self.out_buf.copy_within(self.frame_length..self.frame_length + mv_len, 0);
        self.out_buf[mv_len..mv_len + self.frame_length].copy_from_slice(&out[..self.frame_length]);
        plc::glue_frames(self, &mut out[..l]);
        plc::cng(self, &ctrl, &mut out[..l]);
        self.lag_prev = ctrl.pitch_l[self.nb_subfr - 1];
        l
    }
}

/// The mid/side to left/right state.
#[derive(Clone, Debug, Default)]
struct StereoState {
    pred_prev_q13: [i32; 2],
    s_mid: [i16; 2],
    s_side: [i16; 2],
}

/// Whether a frame is decoded, or its packet was lost (`lostFlag`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    /// Decoded from its packet.
    No,
    /// Lost: concealed.
    Packet,
    /// Lost, and decoded from the LBRR (forward error correction) copy of it in the packet after (concealed where that
    /// packet has none).
    Fec,
}

/// Why SILK couldn't decode a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SilkError {
    /// A frame length or internal rate SILK doesn't have.
    BadArgument,
}

/// The SILK decoder for one Opus stream (`silk_decoder`), resampling to the rate `DecodeControl` gives.
#[derive(Clone, Debug)]
pub struct SilkDecoder {
    channels: [ChannelState; 2],
    stereo: StereoState,
    n_channels_api: usize,
    n_channels_internal: usize,
    prev_decode_only_middle: bool,
}

/// What `SilkDecoder::decode` needs to know about the Opus frame.
#[derive(Clone, Copy, Debug)]
pub struct DecodeControl {
    pub channels_api: usize,
    pub channels_internal: usize,
    /// 10, 20, 40 or 60.
    pub payload_ms: usize,
    /// 8000, 12000 or 16000.
    pub internal_rate: i32,
    /// The rate decoded to: 8000, 12000, 16000, 24000 or 48000.
    pub api_rate: i32,
}

fn stereo_decode_pred(dec: &mut RangeDecoder) -> [i32; 2] {
    let n = dec.icdf(&STEREO_PRED_JOINT_ICDF, 8) as i32;
    let mut ix = [[0i32; 3]; 2];
    ix[0][2] = n / 5;
    ix[1][2] = n - 5 * ix[0][2];
    for row in ix.iter_mut() {
        row[0] = dec.icdf(&UNIFORM3_ICDF, 8) as i32;
        row[1] = dec.icdf(&UNIFORM5_ICDF, 8) as i32;
    }
    let mut pred = [0i32; 2];
    for (n, row) in ix.iter_mut().enumerate() {
        row[0] += 3 * row[2];
        let i0 = row[0].clamp(0, 14) as usize;
        let low = i32::from(STEREO_PRED_QUANT_Q13[i0]);
        let step = smulwb(i32::from(STEREO_PRED_QUANT_Q13[i0 + 1]) - low, 6554);
        pred[n] = smlabb(low, step, 2 * row[1] + 1);
    }
    pred[0] -= pred[1];
    pred
}

fn stereo_ms_to_lr(state: &mut StereoState, x1: &mut [i16], x2: &mut [i16], pred_q13: [i32; 2], fs_khz: i32, frame_length: usize) {
    x1[..2].copy_from_slice(&state.s_mid);
    x2[..2].copy_from_slice(&state.s_side);
    state.s_mid.copy_from_slice(&x1[frame_length..frame_length + 2]);
    state.s_side.copy_from_slice(&x2[frame_length..frame_length + 2]);
    let mut pred0 = state.pred_prev_q13[0];
    let mut pred1 = state.pred_prev_q13[1];
    let interp = (8 * fs_khz) as usize;
    let denom_q16 = (1 << 16) / (8 * fs_khz);
    let delta0 = rshift_round(macros::smulbb(pred_q13[0] - state.pred_prev_q13[0], denom_q16), 16);
    let delta1 = rshift_round(macros::smulbb(pred_q13[1] - state.pred_prev_q13[1], denom_q16), 16);
    for n in 0..frame_length {
        if n < interp {
            pred0 += delta0;
            pred1 += delta1;
        } else if n == interp {
            pred0 = pred_q13[0];
            pred1 = pred_q13[1];
        }
        let (a, b, c) = (i32::from(x1[n]), i32::from(x1[n + 1]), i32::from(x1[n + 2]));
        let sum = (a + c + (b << 1)) << 9;
        let sum = smlawb(i32::from(x2[n + 1]) << 8, sum, pred0);
        let sum = smlawb(sum, b << 11, pred1);
        x2[n + 1] = sat16(rshift_round(sum, 8)) as i16;
    }
    state.pred_prev_q13 = pred_q13;
    for n in 0..frame_length {
        let sum = i32::from(x1[n + 1]) + i32::from(x2[n + 1]);
        let diff = i32::from(x1[n + 1]) - i32::from(x2[n + 1]);
        x1[n + 1] = sat16(sum) as i16;
        x2[n + 1] = sat16(diff) as i16;
    }
}

impl SilkDecoder {
    pub fn new() -> SilkDecoder {
        SilkDecoder {
            channels: [ChannelState::new(), ChannelState::new()],
            stereo: StereoState::default(),
            n_channels_api: 0,
            n_channels_internal: 0,
            prev_decode_only_middle: false,
        }
    }

    /// Forgets everything (`silk_InitDecoder`, with RFC 8251's reset of the stereo state).
    pub fn reset(&mut self) {
        self.channels = [ChannelState::new(), ChannelState::new()];
        self.stereo = StereoState::default();
        self.prev_decode_only_middle = false;
    }

    /// Decodes one SILK frame (10 or 20 ms) of every channel, at the API rate, appending interleaved samples to `out`.
    /// `new_packet` is set for an Opus frame's first SILK frame; `lost` conceals one instead, or decodes its LBRR copy.
    pub fn decode(&mut self, ctl: &DecodeControl, lost: Lost, new_packet: bool, dec: &mut RangeDecoder, out: &mut Vec<i16>)
        -> Result<usize, SilkError> {
        let nch = ctl.channels_internal.clamp(1, 2);
        let api = ctl.channels_api.clamp(1, 2);
        if new_packet {
            for ch in self.channels.iter_mut().take(nch) {
                ch.n_frames_decoded = 0;
            }
        }
        if nch > self.n_channels_internal {
            self.channels[1] = ChannelState::new();
        }
        let stereo_to_mono = nch == 1 && self.n_channels_internal == 2 && ctl.internal_rate == 1000 * self.channels[0].fs_khz;
        if self.channels[0].n_frames_decoded == 0 {
            for ch in self.channels.iter_mut().take(nch) {
                (ch.n_frames_per_packet, ch.nb_subfr) = match ctl.payload_ms {
                    0 | 10 => (1, 2),
                    20 => (1, 4),
                    40 => (2, 4),
                    60 => (3, 4),
                    _ => return Err(SilkError::BadArgument),
                };
                let fs_khz = (ctl.internal_rate >> 10) + 1;
                if fs_khz != 8 && fs_khz != 12 && fs_khz != 16 {
                    return Err(SilkError::BadArgument);
                }
                ch.set_fs(fs_khz, ctl.api_rate);
            }
        }
        if api == 2 && nch == 2 && (self.n_channels_api == 1 || self.n_channels_internal == 1) {
            self.stereo.pred_prev_q13 = [0; 2];
            self.stereo.s_side = [0; 2];
            self.channels[1].resampler = self.channels[0].resampler.clone();
        }
        self.n_channels_api = api;
        self.n_channels_internal = nch;

        if lost != Lost::Packet && self.channels[0].n_frames_decoded == 0 {
            for ch in self.channels.iter_mut().take(nch) {
                for i in 0..ch.n_frames_per_packet {
                    ch.vad_flags[i] = dec.bit_logp(1);
                }
                ch.lbrr_flag = dec.bit_logp(1);
            }
            for ch in self.channels.iter_mut().take(nch) {
                ch.lbrr_flags = [false; MAX_FRAMES_PER_PACKET];
                if ch.lbrr_flag {
                    if ch.n_frames_per_packet == 1 {
                        ch.lbrr_flags[0] = true;
                    } else {
                        let table: &[u8] = if ch.n_frames_per_packet == 2 { &LBRR_FLAGS_2_ICDF } else { &LBRR_FLAGS_3_ICDF };
                        let symbol = dec.icdf(table, 8) + 1;
                        for i in 0..ch.n_frames_per_packet {
                            ch.lbrr_flags[i] = (symbol >> i) & 1 != 0;
                        }
                    }
                }
            }
            // Decoding the packet itself skips the LBRR data (the copies of the frames before, for a lost packet)
            for i in (0..self.channels[0].n_frames_per_packet).filter(|_| lost == Lost::No) {
                for n in 0..nch {
                    if self.channels[n].lbrr_flags[i] {
                        if nch == 2 && n == 0 {
                            stereo_decode_pred(dec);
                            if !self.channels[1].lbrr_flags[i] {
                                dec.icdf(&STEREO_ONLY_CODE_MID_ICDF, 8);
                            }
                        }
                        let cond = if i > 0 && self.channels[n].lbrr_flags[i - 1] { CODE_CONDITIONALLY } else { CODE_INDEPENDENTLY };
                        let ch = &mut self.channels[n];
                        frame::decode_indices(ch, dec, i, true, cond);
                        let mut pulses = [0i32; 320];
                        frame::decode_pulses(dec, &mut pulses, ch.indices.signal_type, ch.indices.quant_offset_type, ch.frame_length);
                    }
                }
            }
        }

        let mut ms_pred_q13 = [0i32; 2];
        let mut decode_only_middle = false;
        let idx = self.channels[0].n_frames_decoded.min(MAX_FRAMES_PER_PACKET - 1);
        if nch == 2 {
            if lost == Lost::No || (lost == Lost::Fec && self.channels[0].lbrr_flags[idx]) {
                ms_pred_q13 = stereo_decode_pred(dec);
                // (For LBRR data, the mid-only flag is there only when the side channel has no LBRR frame)
                let side_coded = if lost == Lost::No { self.channels[1].vad_flags[idx] } else { self.channels[1].lbrr_flags[idx] };
                if !side_coded {
                    decode_only_middle = dec.icdf(&STEREO_ONLY_CODE_MID_ICDF, 8) != 0;
                }
            } else {
                ms_pred_q13 = self.stereo.pred_prev_q13;
            }
        }
        if nch == 2 && !decode_only_middle && self.prev_decode_only_middle {
            let ch = &mut self.channels[1];
            ch.out_buf = [0; 480];
            ch.s_lpc_q14_buf = [0; MAX_LPC_ORDER];
            ch.lag_prev = 100;
            ch.last_gain_index = 10;
            ch.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
            ch.first_frame_after_reset = true;
        }
        let has_side = match lost {
            Lost::No => !decode_only_middle,
            _ => {
                !self.prev_decode_only_middle
                    || (nch == 2 && lost == Lost::Fec && self.channels[1].lbrr_flags.get(self.channels[1].n_frames_decoded).copied().unwrap_or(false))
            }
        };

        let frame_len = self.channels[0].frame_length;
        let mut samples = [vec![0i16; frame_len + 2], vec![0i16; frame_len + 2]];
        let mut n_out = frame_len;
        for n in 0..nch {
            if n == 0 || has_side {
                let frame_index = self.channels[0].n_frames_decoded as isize - n as isize;
                let cond = if frame_index <= 0 {
                    CODE_INDEPENDENTLY
                } else if lost == Lost::Fec {
                    if self.channels[n].lbrr_flags[(frame_index - 1) as usize] { CODE_CONDITIONALLY } else { CODE_INDEPENDENTLY }
                } else if n > 0 && self.prev_decode_only_middle {
                    CODE_INDEPENDENTLY_NO_LTP_SCALING
                } else {
                    CODE_CONDITIONALLY
                };
                let ch = &mut self.channels[n];
                if ch.frame_length != frame_len {
                    return Err(SilkError::BadArgument);
                }
                n_out = ch.decode_frame(dec, &mut samples[n][2..], lost, cond);
            }
            self.channels[n].n_frames_decoded += 1;
        }
        if api == 2 && nch == 2 {
            let fs = self.channels[0].fs_khz;
            let (a, b) = samples.split_at_mut(1);
            stereo_ms_to_lr(&mut self.stereo, &mut a[0], &mut b[0], ms_pred_q13, fs, n_out);
        } else {
            samples[0][..2].copy_from_slice(&self.stereo.s_mid);
            self.stereo.s_mid.copy_from_slice(&samples[0][n_out..n_out + 2]);
        }
        let mut resampled: [Vec<i16>; 2] = [Vec::new(), Vec::new()];
        for n in 0..api.min(nch) {
            self.channels[n].resampler.process(&mut resampled[n], &samples[n][1..n_out + 1]);
        }
        if api == 2 && nch == 1 {
            if stereo_to_mono {
                let mut right = Vec::new();
                self.channels[1].resampler.process(&mut right, &samples[0][1..n_out + 1]);
                resampled[1] = right;
            } else {
                resampled[1] = resampled[0].clone();
            }
        }
        let n_api = resampled[0].len();
        for i in 0..n_api {
            for r in resampled.iter().take(api) {
                out.push(r.get(i).copied().unwrap_or(0));
            }
        }
        if lost == Lost::Packet {
            for ch in self.channels.iter_mut().take(self.n_channels_internal) {
                ch.last_gain_index = 10;
            }
        } else {
            self.prev_decode_only_middle = decode_only_middle;
        }
        Ok(n_api)
    }
}

impl Default for SilkDecoder {
    fn default() -> SilkDecoder {
        SilkDecoder::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rate_and_length_decodes_noise_to_48khz() {
        let mut seed = 7u32;
        for &(rate, ms) in &[(8000, 10), (8000, 20), (12000, 20), (16000, 10), (16000, 40), (12000, 60)] {
            for channels in 1..=2 {
                let mut d = SilkDecoder::new();
                for _ in 0..20 {
                    let bytes: Vec<u8> = (0..80).map(|_| {
                        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                        (seed >> 16) as u8
                    }).collect();
                    let mut dec = RangeDecoder::new(&bytes);
                    let ctl = DecodeControl { channels_api: channels, channels_internal: channels, payload_ms: ms, internal_rate: rate, api_rate: 48000 };
                    let mut out = Vec::new();
                    let mut first = true;
                    let mut total = 0;
                    while total < ms * 48 {
                        total += d.decode(&ctl, Lost::No, first, &mut dec, &mut out).unwrap();
                        first = false;
                    }
                    assert_eq!(out.len(), ms * 48 * channels, "{rate} {ms}");
                }
            }
        }
    }

    #[test]
    fn concealment_and_bad_settings() {
        let mut d = SilkDecoder::new();
        let bytes = [0u8; 4];
        let mut dec = RangeDecoder::new(&bytes);
        let ctl = DecodeControl { channels_api: 1, channels_internal: 1, payload_ms: 20, internal_rate: 16000, api_rate: 48000 };
        let mut out = Vec::new();
        for _ in 0..5 {
            assert_eq!(d.decode(&ctl, Lost::Packet, true, &mut dec, &mut out), Ok(960));
        }
        let bad = DecodeControl { payload_ms: 30, ..ctl };
        assert_eq!(d.decode(&bad, Lost::No, true, &mut dec, &mut out), Err(SilkError::BadArgument));
    }

    #[test]
    fn stereo_prediction_reads_within_the_table() {
        for b in [0u8, 0x55, 0xAA, 0xFF] {
            let bytes = [b; 8];
            let mut dec = RangeDecoder::new(&bytes);
            let p = stereo_decode_pred(&mut dec);
            assert!(p[0].abs() <= 2 * 13732 && p[1].abs() <= 13732, "{p:?}");
        }
    }
}
