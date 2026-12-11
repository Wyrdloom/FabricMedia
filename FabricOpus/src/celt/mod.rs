//! The CELT layer (`celt.c`'s decoder, RFC 6716 section 4.3), in floating point: a frame's header flags and
//! post-filter, band energies, bit allocation, band shapes, then the inverse MDCT, the pitch post-filter (comb
//! filter) and de-emphasis. Always the 48 kHz mode with 2.5 ms short blocks (120 samples) and 120-sample overlap; a
//! decoder at a lower rate leaves out the bands above that rate's limit and takes every 2nd, 3rd, 4th or 6th sample.

mod bands;
mod cwrs;
mod energy;
mod mdct;
mod plc;
mod rate;
pub(crate) mod tables;
mod vq;

use crate::range::{BITRES, RangeDecoder};
use tables::{CACHE_CAPS, EBANDS, WINDOW};

pub const NB_EBANDS: usize = 21;
const SHORT_MDCT: usize = 120;
const MAX_LM: usize = 3;
const OVERLAP: usize = 120;
const DECODE_BUFFER_SIZE: usize = 2048;
const COMBFILTER_MINPERIOD: usize = 15;
/// The pre-emphasis coefficient de-emphasis undoes.
const PREEMPH: f32 = 0.850_006_1;

const TRIM_ICDF: [u8; 11] = [126, 124, 119, 109, 87, 41, 19, 9, 4, 2, 0];
const SPREAD_ICDF: [u8; 4] = [25, 23, 2, 0];
const TAPSET_ICDF: [u8; 3] = [2, 1, 0];
const TF_SELECT_TABLE: [[i8; 8]; 4] = [
    [0, -1, 0, -1, 0, -1, 0, -1],
    [0, -1, 0, -2, 1, 0, 1, -1],
    [0, -2, 0, -3, 2, 0, 1, -1],
    [0, -2, 0, -3, 3, 0, 1, -1],
];

/// 2^x, as the float build works it out (in double precision, then rounded).
pub fn exp2(x: f32) -> f32 {
    (std::f64::consts::LN_2 * f64::from(x)).exp() as f32
}

/// Why a CELT frame was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CeltError {
    /// The frame size isn't one CELT has (2.5, 5, 10 or 20 ms), or the frame is longer than 1275 bytes.
    BadArgument,
    /// The frame used more bits than it has: it's damaged.
    Corrupt,
}

/// One CELT decoder: a channel or two of state carried from frame to frame.
#[derive(Clone, Debug)]
pub struct CeltDecoder {
    channels: usize,
    /// 48 kHz over the rate decoded to (1, 2, 3, 4 or 6).
    downsample: usize,
    /// The channels coded in the current frame (a stereo decoder can be given mono frames).
    pub stream_channels: usize,
    /// The first and one past the last band coded (17 onwards in hybrid; fewer at narrower bandwidths).
    pub start: usize,
    pub end: usize,
    /// The final range of the last frame decoded, which also seeds folding noise.
    pub rng: u32,
    loss_count: u32,
    last_pitch_index: usize,
    lpc: [[f32; plc::LPC_ORDER]; 2],
    postfilter_period: usize,
    postfilter_period_old: usize,
    postfilter_gain: f32,
    postfilter_gain_old: f32,
    postfilter_tapset: usize,
    postfilter_tapset_old: usize,
    preemph_mem: [f32; 2],
    /// Per channel: `DECODE_BUFFER_SIZE` of history, then `OVERLAP` of the next frame's overlap.
    decode_mem: [Vec<f32>; 2],
    old_band_e: [f32; 2 * NB_EBANDS],
    old_log_e: [f32; 2 * NB_EBANDS],
    old_log_e2: [f32; 2 * NB_EBANDS],
    background_log_e: [f32; 2 * NB_EBANDS],
}

fn eb(i: usize) -> usize {
    EBANDS.get(i).copied().unwrap_or(0).max(0) as usize
}

impl CeltDecoder {
    #[cfg(test)]
    pub fn new(channels: usize) -> CeltDecoder {
        CeltDecoder::with_downsample(channels, 1)
    }

    /// A decoder giving every `downsample`th sample of the 48 kHz signal (1, 2, 3, 4 or 6: 48, 24, 16, 12 or 8 kHz).
    pub fn with_downsample(channels: usize, downsample: usize) -> CeltDecoder {
        let mut d = CeltDecoder {
            channels: channels.clamp(1, 2),
            downsample: downsample.clamp(1, 6),
            stream_channels: channels.clamp(1, 2),
            start: 0,
            end: NB_EBANDS,
            rng: 0,
            loss_count: 0,
            last_pitch_index: 0,
            lpc: [[0.0; plc::LPC_ORDER]; 2],
            postfilter_period: 0,
            postfilter_period_old: 0,
            postfilter_gain: 0.0,
            postfilter_gain_old: 0.0,
            postfilter_tapset: 0,
            postfilter_tapset_old: 0,
            preemph_mem: [0.0; 2],
            decode_mem: [vec![0.0; DECODE_BUFFER_SIZE + OVERLAP], vec![0.0; DECODE_BUFFER_SIZE + OVERLAP]],
            old_band_e: [0.0; 2 * NB_EBANDS],
            old_log_e: [0.0; 2 * NB_EBANDS],
            old_log_e2: [0.0; 2 * NB_EBANDS],
            background_log_e: [0.0; 2 * NB_EBANDS],
        };
        d.reset();
        d
    }

    /// Forgets everything from earlier frames.
    pub fn reset(&mut self) {
        self.rng = 0;
        self.loss_count = 0;
        self.last_pitch_index = 0;
        self.lpc = [[0.0; plc::LPC_ORDER]; 2];
        self.postfilter_period = 0;
        self.postfilter_period_old = 0;
        self.postfilter_gain = 0.0;
        self.postfilter_gain_old = 0.0;
        self.postfilter_tapset = 0;
        self.postfilter_tapset_old = 0;
        self.preemph_mem = [0.0; 2];
        for m in self.decode_mem.iter_mut() {
            m.iter_mut().for_each(|v| *v = 0.0);
        }
        self.old_band_e = [0.0; 2 * NB_EBANDS];
        self.old_log_e = [-28.0; 2 * NB_EBANDS];
        self.old_log_e2 = [-28.0; 2 * NB_EBANDS];
        self.background_log_e = [0.0; 2 * NB_EBANDS];
    }

    /// Decodes `data` (a frame, or `None` to conceal a lost one) as `frame_size` samples per channel at the decoder's
    /// rate into `pcm` (interleaved, `channels` per sample). `dec`, when given, is a range decoder already part way
    /// through the frame (hybrid frames start with SILK's data).
    pub fn decode<'a>(&mut self, data: Option<&'a [u8]>, pcm: &mut [f32], frame_size: usize, dec: Option<&mut RangeDecoder<'a>>)
        -> Result<usize, CeltError> {
        let cc = self.channels;
        let c = self.stream_channels.min(2);
        let Some(lm) = (0..=MAX_LM).find(|&lm| SHORT_MDCT << lm == frame_size * self.downsample) else { return Err(CeltError::BadArgument) };
        let m = 1usize << lm;
        let n = m * SHORT_MDCT;
        if pcm.len() < frame_size * cc {
            return Err(CeltError::BadArgument);
        }
        let len = data.map_or(0, <[u8]>::len);
        if len > 1275 {
            return Err(CeltError::BadArgument);
        }
        let eff_end = self.end.min(NB_EBANDS);
        let data = match data {
            Some(d) if d.len() > 1 => d,
            _ => {
                self.decode_lost(pcm, n, lm);
                return Ok(frame_size);
            }
        };
        let mut own;
        let dec: &mut RangeDecoder<'a> = match dec {
            Some(d) => d,
            None => {
                own = RangeDecoder::new(data);
                &mut own
            }
        };
        let start = self.start.min(NB_EBANDS);
        let end = self.end.clamp(start, NB_EBANDS);

        let mut x = vec![0.0f32; c * n];
        let mut band_e = [0.0f32; 2 * NB_EBANDS];
        if c == 1 {
            for i in 0..NB_EBANDS {
                self.old_band_e[i] = self.old_band_e[i].max(self.old_band_e[NB_EBANDS + i]);
            }
        }
        let mut total_bits = len as i32 * 8;
        let mut tell = dec.tell();
        let silence = if tell >= total_bits {
            true
        } else if tell == 1 {
            dec.bit_logp(15)
        } else {
            false
        };
        if silence {
            tell = len as i32 * 8;
            dec.nbits_total += tell - dec.tell();
        }
        let mut postfilter_gain = 0.0f32;
        let mut postfilter_pitch = 0usize;
        let mut postfilter_tapset = 0usize;
        if start == 0 && tell + 16 <= total_bits {
            if dec.bit_logp(1) {
                let octave = dec.uint(6);
                postfilter_pitch = ((16usize << octave) + dec.bits(4 + octave) as usize).saturating_sub(1);
                let qg = dec.bits(3);
                if dec.tell() + 2 <= total_bits {
                    postfilter_tapset = dec.icdf(&TAPSET_ICDF, 2);
                }
                postfilter_gain = 0.09375 * (qg + 1) as f32;
            }
            tell = dec.tell();
        }
        let is_transient = if lm > 0 && tell + 3 <= total_bits {
            let t = dec.bit_logp(3);
            tell = dec.tell();
            t
        } else {
            false
        };
        let short_blocks = is_transient;
        let intra_ener = tell + 3 <= total_bits && dec.bit_logp(3);
        energy::unquant_coarse(start, end, &mut self.old_band_e, intra_ener, dec, c, lm);

        let mut tf_res = [0i32; NB_EBANDS];
        tf_decode(start, end, is_transient, &mut tf_res, lm, dec);

        tell = dec.tell();
        let spread = if tell + 4 <= total_bits { dec.icdf(&SPREAD_ICDF, 5) as i32 } else { 2 };

        let mut cap = [0i32; NB_EBANDS];
        for (i, slot) in cap.iter_mut().enumerate() {
            let w = ((eb(i + 1) - eb(i)) << lm) as i32;
            *slot = ((i32::from(CACHE_CAPS[NB_EBANDS * (2 * lm + c - 1) + i]) + 64) * c as i32 * w) >> 2;
        }
        let mut offsets = [0i32; NB_EBANDS];
        let mut dynalloc_logp = 6;
        total_bits <<= BITRES;
        let mut tellf = dec.tell_frac();
        for i in start..end {
            let width = ((c * (eb(i + 1) - eb(i))) << lm) as i32;
            let quanta = (width << BITRES).min((6 << BITRES).max(width));
            let mut loop_logp = dynalloc_logp;
            let mut boost = 0;
            while tellf + (loop_logp << BITRES) < total_bits && boost < cap[i] {
                let flag = dec.bit_logp(loop_logp as u32);
                tellf = dec.tell_frac();
                if !flag {
                    break;
                }
                boost += quanta;
                total_bits -= quanta;
                loop_logp = 1;
            }
            offsets[i] = boost;
            if boost > 0 {
                dynalloc_logp = 2.max(dynalloc_logp - 1);
            }
        }
        let alloc_trim = if tellf + (6 << BITRES) <= total_bits { dec.icdf(&TRIM_ICDF, 7) as i32 } else { 5 };
        let mut bits = ((len as i32 * 8) << BITRES) - dec.tell_frac() - 1;
        let anti_collapse_rsv = if is_transient && lm >= 2 && bits >= ((lm as i32 + 2) << BITRES) { 1 << BITRES } else { 0 };
        bits -= anti_collapse_rsv;
        let alloc = rate::compute_allocation(start, end, &offsets, &cap, alloc_trim, bits, c as i32, lm as i32, dec);

        energy::unquant_fine(start, end, &mut self.old_band_e, &alloc.fine_quant, dec, c);

        let mut collapse_masks = [0u8; 2 * NB_EBANDS];
        {
            let (xs, ys) = x.split_at_mut(n);
            let y = if c == 2 { Some(&mut ys[..n]) } else { None };
            bands::quant_all_bands(start, end, xs, y, &mut collapse_masks, &alloc.pulses, short_blocks, spread, alloc.dual_stereo,
                alloc.intensity, &tf_res, (len as i32 * (8 << BITRES)) - anti_collapse_rsv, alloc.balance, dec, lm, alloc.coded_bands,
                &mut self.rng, self.channels == 1);
        }
        let anti_collapse_on = anti_collapse_rsv > 0 && dec.bits(1) != 0;
        energy::unquant_finalise(start, end, &mut self.old_band_e, &alloc.fine_quant, &alloc.fine_priority, len as i32 * 8 - dec.tell(),
            dec, c);
        if anti_collapse_on {
            bands::anti_collapse(&mut x, &collapse_masks, lm, c, n, start, end, &self.old_band_e, &self.old_log_e, &self.old_log_e2,
                &alloc.pulses, self.rng);
        }
        energy::log2amp(start, end, &mut band_e, &self.old_band_e, c);
        if silence {
            band_e = [0.0; 2 * NB_EBANDS];
            for v in self.old_band_e.iter_mut().take(c * NB_EBANDS) {
                *v = -28.0;
            }
        }

        // Synthesis
        let mut freq = vec![0.0f32; cc.max(c) * n];
        for ch in 0..c {
            bands::denormalise_bands(&x[ch * n..(ch + 1) * n], &mut freq[ch * n..(ch + 1) * n], &band_e[ch * NB_EBANDS..], eff_end, m, n);
        }
        for mem in self.decode_mem.iter_mut().take(cc) {
            mem.copy_within(n..DECODE_BUFFER_SIZE, 0);
        }
        for ch in 0..c {
            for v in freq[ch * n..ch * n + (m * eb(start)).min(n)].iter_mut() {
                *v = 0.0;
            }
            let bound = (m * eb(eff_end)).min(n / self.downsample);
            for v in freq[ch * n + bound..(ch + 1) * n].iter_mut() {
                *v = 0.0;
            }
        }
        if cc == 2 && c == 1 {
            freq.copy_within(0..n, n);
        }
        if cc == 1 && c == 2 {
            for i in 0..n {
                freq[i] = 0.5 * (freq[i] + freq[n + i]);
            }
        }
        self.inverse_mdcts(&freq, short_blocks, n, lm);

        for ch in 0..cc {
            self.postfilter_period = self.postfilter_period.max(COMBFILTER_MINPERIOD);
            self.postfilter_period_old = self.postfilter_period_old.max(COMBFILTER_MINPERIOD);
            let mem = &mut self.decode_mem[ch];
            let syn = DECODE_BUFFER_SIZE - n;
            comb_filter(mem, syn, self.postfilter_period_old, self.postfilter_period, SHORT_MDCT, self.postfilter_gain_old,
                self.postfilter_gain, self.postfilter_tapset_old, self.postfilter_tapset, Some(&WINDOW), OVERLAP);
            if lm != 0 {
                comb_filter(mem, syn + SHORT_MDCT, self.postfilter_period, postfilter_pitch, n - SHORT_MDCT, self.postfilter_gain,
                    postfilter_gain, self.postfilter_tapset, postfilter_tapset, Some(&WINDOW), OVERLAP);
            }
        }
        self.postfilter_period_old = self.postfilter_period;
        self.postfilter_gain_old = self.postfilter_gain;
        self.postfilter_tapset_old = self.postfilter_tapset;
        self.postfilter_period = postfilter_pitch;
        self.postfilter_gain = postfilter_gain;
        self.postfilter_tapset = postfilter_tapset;
        if lm != 0 {
            self.postfilter_period_old = self.postfilter_period;
            self.postfilter_gain_old = self.postfilter_gain;
            self.postfilter_tapset_old = self.postfilter_tapset;
        }
        if c == 1 {
            let (a, b) = self.old_band_e.split_at_mut(NB_EBANDS);
            b.copy_from_slice(a);
        }
        if !is_transient {
            self.old_log_e2 = self.old_log_e;
            self.old_log_e = self.old_band_e;
            for i in 0..2 * NB_EBANDS {
                self.background_log_e[i] = (self.background_log_e[i] + m as f32 * 0.001).min(self.old_band_e[i]);
            }
        } else {
            for i in 0..2 * NB_EBANDS {
                self.old_log_e[i] = self.old_log_e[i].min(self.old_band_e[i]);
            }
        }
        for ch in 0..2 {
            for i in (0..start).chain(end..NB_EBANDS) {
                self.old_band_e[ch * NB_EBANDS + i] = 0.0;
                self.old_log_e[ch * NB_EBANDS + i] = -28.0;
                self.old_log_e2[ch * NB_EBANDS + i] = -28.0;
            }
        }
        self.rng = dec.final_range();
        self.deemphasis(pcm, n);
        self.loss_count = 0;
        if dec.tell() > 8 * len as i32 {
            return Err(CeltError::Corrupt);
        }
        Ok(frame_size)
    }

    /// The inverse MDCT of each channel's `freq` into the end of its history, overlap-added with the last frame.
    fn inverse_mdcts(&mut self, freq: &[f32], short_blocks: bool, n: usize, lm: usize) {
        let (n2, b, shift) = if short_blocks { (SHORT_MDCT, 1usize << lm, MAX_LM) } else { (n, 1, MAX_LM - lm) };
        let mut x = vec![0.0f32; n + OVERLAP];
        for ch in 0..self.channels {
            x.iter_mut().for_each(|v| *v = 0.0);
            for blk in 0..b {
                mdct::backward(&freq[ch * n + blk..], &mut x[n2 * blk..], &WINDOW, OVERLAP, shift, b);
            }
            let mem = &mut self.decode_mem[ch];
            let out = DECODE_BUFFER_SIZE - n;
            for j in 0..OVERLAP {
                mem[out + j] = x[j] + mem[DECODE_BUFFER_SIZE + j];
            }
            mem[out + OVERLAP..out + n].copy_from_slice(&x[OVERLAP..n]);
            mem[DECODE_BUFFER_SIZE..DECODE_BUFFER_SIZE + OVERLAP].copy_from_slice(&x[n..n + OVERLAP]);
        }
    }

    /// Takes the last `n` samples of each channel's history out through the de-emphasis filter, scaled to +-1: every
    /// one at 48 kHz, every `downsample`th at a lower rate.
    fn deemphasis(&mut self, pcm: &mut [f32], n: usize) {
        let cc = self.channels;
        let ds = self.downsample;
        for ch in 0..cc {
            let mem = &self.decode_mem[ch];
            let mut m = self.preemph_mem[ch];
            for j in 0..n {
                let x = mem[DECODE_BUFFER_SIZE - n + j];
                let tmp = x + m;
                m = PREEMPH * tmp;
                if j % ds == 0
                    && let Some(o) = pcm.get_mut(j / ds * cc + ch)
                {
                    *o = tmp * (1.0 / 32768.0);
                }
            }
            self.preemph_mem[ch] = m;
        }
    }
}

/// Reads which bands change their time-frequency resolution.
fn tf_decode(start: usize, end: usize, is_transient: bool, tf_res: &mut [i32; NB_EBANDS], lm: usize, dec: &mut RangeDecoder) {
    let mut budget = dec.storage * 8;
    let mut tell = dec.tell() as u32;
    let mut logp = if is_transient { 2 } else { 4 };
    let tf_select_rsv = lm > 0 && tell + logp < budget;
    budget -= u32::from(tf_select_rsv);
    let mut tf_changed = 0;
    let mut curr = 0;
    for slot in tf_res.iter_mut().take(end).skip(start) {
        if tell + logp <= budget {
            curr ^= i32::from(dec.bit_logp(logp));
            tell = dec.tell() as u32;
            tf_changed |= curr;
        }
        *slot = curr;
        logp = if is_transient { 4 } else { 5 };
    }
    let t = 4 * usize::from(is_transient);
    let mut tf_select = 0;
    if tf_select_rsv && TF_SELECT_TABLE[lm][t + tf_changed as usize] != TF_SELECT_TABLE[lm][t + 2 + tf_changed as usize] {
        tf_select = usize::from(dec.bit_logp(1));
    }
    for slot in tf_res.iter_mut().take(end).skip(start) {
        *slot = i32::from(TF_SELECT_TABLE[lm][t + 2 * tf_select + (*slot & 1) as usize]);
    }
}

/// The pitch post-filter over `n` samples of `buf` from `at`, cross-fading from (`t0`, `g0`, `tapset0`) to the new
/// period, gain and taps over the first `overlap` samples. Reads up to `t + 2` samples before `at`.
#[allow(clippy::too_many_arguments)]
fn comb_filter(buf: &mut [f32], at: usize, t0: usize, t1: usize, n: usize, g0: f32, g1: f32, tapset0: usize, tapset1: usize,
    window: Option<&[f32]>, overlap: usize) {
    // (the reference's Q15 constants, each a whole number of 4096ths)
    const GAINS: [[f32; 3]; 3] = [
        [1256.0 / 4096.0, 889.0 / 4096.0, 531.0 / 4096.0],
        [1900.0 / 4096.0, 1098.0 / 4096.0, 0.0],
        [3276.0 / 4096.0, 410.0 / 4096.0, 0.0],
    ];
    // (with no gain the filter changes nothing; this also keeps a period of 0, before any frame set one, from reading
    // past the end)
    if (g0 == 0.0 && g1 == 0.0) || at < t0.max(t1) + 2 || at + n + 2 > buf.len() {
        return;
    }
    let ts0 = tapset0.min(2);
    let ts1 = tapset1.min(2);
    let g00 = g0 * GAINS[ts0][0];
    let g01 = g0 * GAINS[ts0][1];
    let g02 = g0 * GAINS[ts0][2];
    let g10 = g1 * GAINS[ts1][0];
    let g11 = g1 * GAINS[ts1][1];
    let g12 = g1 * GAINS[ts1][2];
    // (in place: each output sample reads only earlier inputs at least a period back, which the reference also
    // reads after they're filtered)
    let overlap = if window.is_some() { overlap.min(n) } else { 0 };
    for i in 0..overlap {
        let w = window.map_or(0.0, |w| w.get(i).copied().unwrap_or(0.0));
        let f = w * w;
        let x = |k: usize| buf[k];
        let p = at + i;
        let y = x(p)
            + ((1.0 - f) * g00) * x(p - t0)
            + ((1.0 - f) * g01) * x(p - t0 - 1)
            + ((1.0 - f) * g01) * x(p - t0 + 1)
            + ((1.0 - f) * g02) * x(p - t0 - 2)
            + ((1.0 - f) * g02) * x(p - t0 + 2)
            + (f * g10) * x(p - t1)
            + (f * g11) * x(p - t1 - 1)
            + (f * g11) * x(p - t1 + 1)
            + (f * g12) * x(p - t1 - 2)
            + (f * g12) * x(p - t1 + 2);
        buf[p] = y;
    }
    for i in overlap..n {
        let p = at + i;
        let x = |k: usize| buf[k];
        let y = x(p) + g10 * x(p - t1) + g11 * x(p - t1 - 1) + g11 * x(p - t1 + 1) + g12 * x(p - t1 - 2) + g12 * x(p - t1 + 2);
        buf[p] = y;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_frame_size_decodes_silence_from_a_silence_flag() {
        for lm in 0..4 {
            let n = SHORT_MDCT << lm;
            let mut d = CeltDecoder::new(2);
            let mut pcm = vec![1.0f32; 2 * n];
            // 0xFF, 0xFF: the silence bit (1 in 2^15) reads as set from all-ones bytes
            assert_eq!(d.decode(Some(&[0xFF, 0xFF]), &mut pcm, n, None), Ok(n));
            assert!(pcm.iter().all(|v| v.abs() < 1e-6), "lm {lm}");
        }
    }

    #[test]
    fn other_frame_sizes_are_refused() {
        let mut d = CeltDecoder::new(1);
        let mut pcm = vec![0.0f32; 1000];
        assert_eq!(d.decode(Some(&[1, 2, 3]), &mut pcm, 100, None), Err(CeltError::BadArgument));
    }

    #[test]
    fn noise_decodes_to_finite_samples_or_an_error() {
        let mut seed = 12345u32;
        let mut d = CeltDecoder::new(2);
        for round in 0..200 {
            let len = 2 + (round * 7) % 300;
            let bytes: Vec<u8> = (0..len).map(|_| {
                seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                (seed >> 16) as u8
            }).collect();
            let n = SHORT_MDCT << (round % 4);
            d.stream_channels = 1 + round % 2;
            d.start = if round % 5 == 0 { 17 } else { 0 };
            d.end = [13, 17, 19, 21][round % 4];
            let mut pcm = vec![0.0f32; 2 * n];
            if d.decode(Some(&bytes), &mut pcm, n, None).is_ok() {
                assert!(pcm.iter().all(|v| v.is_finite()), "round {round}");
            }
        }
    }

    #[test]
    fn lost_frames_decode_to_finite_noise() {
        let mut d = CeltDecoder::new(1);
        let mut pcm = vec![0.0f32; 960];
        for _ in 0..30 {
            d.decode(None, &mut pcm, 960, None).unwrap();
            assert!(pcm.iter().all(|v| v.is_finite()));
        }
    }

    #[test]
    fn tf_changes_follow_the_select_table() {
        let bytes = [0u8; 8];
        let mut dec = RangeDecoder::new(&bytes);
        let mut tf = [0; NB_EBANDS];
        tf_decode(0, NB_EBANDS, false, &mut tf, 3, &mut dec);
        // all flags read 0, and tf_select 0: the table's first entry for long blocks
        assert!(tf.iter().all(|&v| v == 0));
        let mut dec = RangeDecoder::new(&bytes);
        tf_decode(0, NB_EBANDS, true, &mut tf, 3, &mut dec);
        assert!(tf.iter().all(|&v| v == i32::from(TF_SELECT_TABLE[3][4])));
    }
}
