//! CELT's concealment of a lost frame (`celt_decode_lost` in `celt.c`, with `pitch.c` and `celt_lpc.c`): for the
//! first few losses of a CELT-only stream, the last pitch period repeated through an LPC model of the last frame,
//! decaying as the signal was; after that, or in hybrid, noise at the last band energies.

use super::bands::{self, lcg_rand};
use super::tables::WINDOW;
use super::{CeltDecoder, DECODE_BUFFER_SIZE, NB_EBANDS, OVERLAP, comb_filter, eb, energy, vq};

pub const LPC_ORDER: usize = 24;
const MAX_PERIOD: usize = 1024;

/// Autocorrelation of `x` (its ends windowed by `overlap` samples of the window), lags 0 to `lag`.
fn autocorr(x: &[f32], ac: &mut [f32], window: Option<&[f32]>, overlap: usize, lag: usize) {
    let n = x.len();
    let mut xx = x.to_vec();
    if let Some(w) = window {
        for i in 0..overlap.min(n / 2) {
            xx[i] = x[i] * w[i];
            xx[n - i - 1] = x[n - i - 1] * w[i];
        }
    }
    for l in (0..=lag).rev() {
        let mut d = 0.0f32;
        for i in l..n {
            d += xx[i] * xx[i - l];
        }
        ac[l] = d;
    }
    ac[0] += 10.0;
}

/// Linear prediction coefficients from an autocorrelation (Levinson-Durbin).
fn lpc(out: &mut [f32], ac: &[f32]) {
    let p = out.len();
    out.iter_mut().for_each(|v| *v = 0.0);
    let mut error = ac[0];
    if ac[0] == 0.0 {
        return;
    }
    for i in 0..p {
        let mut rr = 0.0f32;
        for j in 0..i {
            rr += out[j] * ac[i - j];
        }
        rr += ac[i + 1];
        let r = -(rr / error);
        out[i] = r;
        for j in 0..(i + 1) >> 1 {
            let tmp1 = out[j];
            let tmp2 = out[i - 1 - j];
            out[j] = tmp1 + r * tmp2;
            out[i - 1 - j] = tmp2 + r * tmp1;
        }
        error -= r * r * error;
        if error < 0.001 * ac[0] {
            break;
        }
    }
}

/// An FIR filter, in place; `mem` holds the last inputs, newest first.
fn fir(x: &mut [f32], num: &[f32], mem: &mut [f32]) {
    let ord = num.len();
    for v in x.iter_mut() {
        let xi = *v;
        let mut sum = xi;
        for j in 0..ord {
            sum += num[j] * mem[j];
        }
        mem.copy_within(0..ord - 1, 1);
        mem[0] = xi;
        *v = sum;
    }
}

/// An IIR filter, in place; `mem` holds the last outputs, newest first.
fn iir(x: &mut [f32], den: &[f32], mem: &mut [f32]) {
    let ord = den.len();
    for v in x.iter_mut() {
        let mut sum = *v;
        for j in 0..ord {
            sum -= den[j] * mem[j];
        }
        mem.copy_within(0..ord - 1, 1);
        mem[0] = sum;
        *v = sum;
    }
}

/// The channels' history, low-passed and halved in rate, then whitened, for the pitch search.
fn pitch_downsample(x: &[&[f32]], len: usize) -> Vec<f32> {
    let half = len >> 1;
    let mut x_lp = vec![0.0f32; half];
    for (c, xc) in x.iter().enumerate() {
        for i in 1..half {
            let v = 0.5 * (0.5 * (xc[2 * i - 1] + xc[2 * i + 1]) + xc[2 * i]);
            if c == 0 { x_lp[i] = v } else { x_lp[i] += v }
        }
        let v = 0.5 * (0.5 * xc[1] + xc[0]);
        if c == 0 { x_lp[0] = v } else { x_lp[0] += v }
    }
    let mut ac = [0.0f32; 5];
    autocorr(&x_lp, &mut ac, None, 0, 4);
    ac[0] *= 1.0001;
    for (i, a) in ac.iter_mut().enumerate().skip(1) {
        *a -= *a * (0.008 * i as f32) * (0.008 * i as f32);
    }
    let mut lpc4 = [0.0f32; 4];
    lpc(&mut lpc4, &ac);
    let mut tmp = 1.0f32;
    for v in lpc4.iter_mut() {
        tmp *= 0.9;
        *v *= tmp;
    }
    let mut mem = [0.0f32; 4];
    fir(&mut x_lp, &lpc4, &mut mem);
    let mut mem = [0.0f32; 1];
    fir(&mut x_lp, &[0.8], &mut mem);
    x_lp
}

fn find_best_pitch(xcorr: &[f32], y: &[f32], len: usize, max_pitch: usize) -> [usize; 2] {
    let mut syy = 1.0f32;
    let mut best_num = [-1.0f32; 2];
    let mut best_den = [0.0f32; 2];
    let mut best = [0usize, 1];
    for &v in &y[..len] {
        syy += v * v;
    }
    for i in 0..max_pitch {
        if xcorr[i] > 0.0 {
            let num = xcorr[i] * xcorr[i];
            if num * best_den[1] > best_num[1] * syy {
                if num * best_den[0] > best_num[0] * syy {
                    best_num[1] = best_num[0];
                    best_den[1] = best_den[0];
                    best[1] = best[0];
                    best_num[0] = num;
                    best_den[0] = syy;
                    best[0] = i;
                } else {
                    best_num[1] = num;
                    best_den[1] = syy;
                    best[1] = i;
                }
            }
        }
        syy += y[i + len] * y[i + len] - y[i] * y[i];
        syy = syy.max(1.0);
    }
    best
}

/// The lag (at the downsampled rate) at which `y` best matches `x_lp`.
fn pitch_search(x_lp: &[f32], y: &[f32], len: usize, max_pitch: usize) -> usize {
    let lag = len + max_pitch;
    let x4: Vec<f32> = (0..len >> 2).map(|j| x_lp[2 * j]).collect();
    let y4: Vec<f32> = (0..lag >> 2).map(|j| y[2 * j]).collect();
    let mut xcorr = vec![0.0f32; max_pitch >> 1];
    for i in 0..max_pitch >> 2 {
        let mut sum = 0.0f32;
        for j in 0..len >> 2 {
            sum += x4[j] * y4[i + j];
        }
        xcorr[i] = sum.max(-1.0);
    }
    let best = find_best_pitch(&xcorr, &y4, len >> 2, max_pitch >> 2);
    for i in 0..max_pitch >> 1 {
        xcorr[i] = 0.0;
        if (i as isize - 2 * best[0] as isize).abs() > 2 && (i as isize - 2 * best[1] as isize).abs() > 2 {
            continue;
        }
        let mut sum = 0.0f32;
        for j in 0..len >> 1 {
            sum += x_lp[j] * y[i + j];
        }
        xcorr[i] = sum.max(-1.0);
    }
    let best = find_best_pitch(&xcorr, y, len >> 1, max_pitch >> 1);
    let offset: isize = if best[0] > 0 && best[0] < (max_pitch >> 1) - 1 {
        let (a, b, c) = (xcorr[best[0] - 1], xcorr[best[0]], xcorr[best[0] + 1]);
        if (c - a) > 0.7 * (b - a) {
            1
        } else if (a - c) > 0.7 * (b - c) {
            -1
        } else {
            0
        }
    } else {
        0
    };
    (2 * best[0] as isize - offset).max(0) as usize
}

impl CeltDecoder {
    /// Conceals a lost frame of `n` samples into `pcm`.
    pub(super) fn decode_lost(&mut self, pcm: &mut [f32], n: usize, lm: usize) {
        if self.loss_count >= 5 || self.start != 0 {
            self.noise_plc(n, lm);
        } else {
            self.pitch_plc(n);
        }
        self.deemphasis(pcm, n);
        self.loss_count += 1;
    }

    fn noise_plc(&mut self, n: usize, lm: usize) {
        let c = self.channels;
        let start = self.start.min(NB_EBANDS);
        let end = self.end.clamp(start, NB_EBANDS);
        let mut band_e = [0.0f32; 2 * NB_EBANDS];
        if self.loss_count >= 5 {
            energy::log2amp(start, end, &mut band_e, &self.background_log_e, c);
        } else {
            let decay = if self.loss_count == 0 { 1.5 } else { 0.5 };
            for ch in 0..c {
                for i in start..end {
                    self.old_band_e[ch * NB_EBANDS + i] -= decay;
                }
            }
            energy::log2amp(start, end, &mut band_e, &self.old_band_e, c);
        }
        let mut seed = self.rng;
        let mut x = vec![0.0f32; c * n];
        for ch in 0..c {
            for i in start..NB_EBANDS {
                let boffs = n * ch + (eb(i) << lm);
                let blen = (eb(i + 1) - eb(i)) << lm;
                for v in x[boffs..boffs + blen].iter_mut() {
                    seed = lcg_rand(seed);
                    *v = ((seed as i32) >> 20) as f32;
                }
                vq::renormalise_vector(&mut x[boffs..boffs + blen], 1.0);
            }
            for v in x[n * ch + (eb(end) << lm).min(n)..n * (ch + 1)].iter_mut() {
                *v = 0.0;
            }
        }
        self.rng = seed;
        let mut freq = vec![0.0f32; c * n];
        for ch in 0..c {
            bands::denormalise_bands(&x[ch * n..(ch + 1) * n], &mut freq[ch * n..(ch + 1) * n], &band_e[ch * NB_EBANDS..], NB_EBANDS,
                1 << lm, n);
            for v in freq[ch * n..ch * n + (eb(start) << lm).min(n)].iter_mut() {
                *v = 0.0;
            }
            for v in freq[ch * n + (eb(end) << lm).min(n / self.downsample)..(ch + 1) * n].iter_mut() {
                *v = 0.0;
            }
        }
        // (move the history along a frame, as a decoded frame does, so what comes next follows on from this)
        for mem in self.decode_mem.iter_mut().take(c) {
            mem.copy_within(n..DECODE_BUFFER_SIZE, 0);
        }
        self.inverse_mdcts(&freq, false, n, lm);
    }

    fn pitch_plc(&mut self, n: usize) {
        let c = self.channels;
        let overlap = OVERLAP;
        let len = n + overlap;
        let om = DECODE_BUFFER_SIZE - MAX_PERIOD;
        let mut fade = 1.0f32;
        let pitch_index = if self.loss_count == 0 {
            let hist: Vec<&[f32]> = self.decode_mem.iter().take(c).map(|m| &m[..DECODE_BUFFER_SIZE]).collect();
            let pitch_buf = pitch_downsample(&hist, DECODE_BUFFER_SIZE);
            let poffset = 720;
            let found = pitch_search(&pitch_buf[poffset >> 1..], &pitch_buf, DECODE_BUFFER_SIZE - poffset, poffset - 100);
            let p = poffset.saturating_sub(found).max(1);
            self.last_pitch_index = p;
            p
        } else {
            fade = 0.8;
            self.last_pitch_index.max(1)
        };
        for ch in 0..c {
            let mem_all = &mut self.decode_mem[ch];
            let mut exc: Vec<f32> = mem_all[om..om + MAX_PERIOD].to_vec();
            let lpc_c = &mut self.lpc[ch];
            if self.loss_count == 0 {
                let mut ac = [0.0f32; LPC_ORDER + 1];
                autocorr(&exc, &mut ac, Some(&WINDOW), overlap, LPC_ORDER);
                ac[0] *= 1.0001;
                for (i, a) in ac.iter_mut().enumerate().skip(1) {
                    *a -= *a * (0.008 * i as f32) * (0.008 * i as f32);
                }
                lpc(lpc_c, &ac);
            }
            let mut fmem = [0.0f32; LPC_ORDER];
            for (i, m) in fmem.iter_mut().enumerate() {
                *m = mem_all[om + MAX_PERIOD - 1 - i];
            }
            fir(&mut exc, lpc_c, &mut fmem);
            // Is the waveform decaying, and how fast?
            let period = pitch_index.min(MAX_PERIOD / 2);
            let (mut e1, mut e2) = (1.0f32, 1.0f32);
            for i in 0..period {
                let a = exc[MAX_PERIOD - period + i];
                e1 += a * a;
                let b = exc.get((MAX_PERIOD + i).wrapping_sub(2 * period)).copied().unwrap_or(0.0);
                e2 += b * b;
            }
            if e1 > e2 {
                e1 = e2;
            }
            let mut decay = (e1 / e2).sqrt();
            // Repeat the last period, decaying
            let mut e = vec![0.0f32; len + overlap];
            let mut offset = MAX_PERIOD as isize - pitch_index as isize;
            let mut s1 = 0.0f32;
            for (i, ev) in e.iter_mut().enumerate() {
                if offset + i as isize >= MAX_PERIOD as isize {
                    offset -= pitch_index as isize;
                    decay *= decay;
                }
                let k = (offset + i as isize).max(0) as usize;
                *ev = decay * exc.get(k).copied().unwrap_or(0.0);
                let tmp = mem_all[om + k.min(MAX_PERIOD + overlap - 1)];
                s1 += tmp * tmp;
            }
            for (i, m) in fmem.iter_mut().enumerate() {
                *m = mem_all[om + MAX_PERIOD - 1 - i];
            }
            for v in e.iter_mut() {
                *v *= fade;
            }
            iir(&mut e, lpc_c, &mut fmem);
            let s2: f32 = e[..len + overlap].iter().fold(0.0, |s, v| s + v * v);
            // (written so a NaN also zeroes it)
            if s1.partial_cmp(&(0.2 * s2)) != Some(std::cmp::Ordering::Greater) {
                e.iter_mut().for_each(|v| *v = 0.0);
            } else if s1 < s2 {
                let ratio = ((s1 + 1.0) / (s2 + 1.0)).sqrt();
                e.iter_mut().for_each(|v| *v *= ratio);
            }
            // The post-filter over the last frame's overlap, then shift the history along
            comb_filter(mem_all, om + MAX_PERIOD, self.postfilter_period, self.postfilter_period, overlap, self.postfilter_gain,
                self.postfilter_gain, self.postfilter_tapset, self.postfilter_tapset, None, 0);
            mem_all.copy_within(om + n..om + MAX_PERIOD + overlap, om);
            // TDAC, so the concealed audio blends with the frames on both sides
            for i in 0..overlap / 2 {
                let tmp = WINDOW[i] * e[n + overlap - 1 - i] + WINDOW[overlap - i - 1] * e[n + i];
                mem_all[om + MAX_PERIOD + i] = WINDOW[overlap - i - 1] * tmp;
                mem_all[om + MAX_PERIOD + overlap - i - 1] = WINDOW[i] * tmp;
            }
            mem_all[om + MAX_PERIOD - n..om + MAX_PERIOD].copy_from_slice(&e[..n]);
            // The pre-filter over the next frame's overlap (the post-filter is applied then)
            let t = self.postfilter_period;
            let mut pre = vec![0.0f32; overlap];
            comb_filter_into(mem_all, om + MAX_PERIOD, &mut pre, t, -self.postfilter_gain, self.postfilter_tapset);
            mem_all[om + MAX_PERIOD..om + MAX_PERIOD + overlap].copy_from_slice(&pre);
        }
    }
}

/// The comb filter with one period and gain, from `src` at `at` into `dst` (not in place).
fn comb_filter_into(src: &[f32], at: usize, dst: &mut [f32], t: usize, g: f32, tapset: usize) {
    const GAINS: [[f32; 3]; 3] = [
        [1256.0 / 4096.0, 889.0 / 4096.0, 531.0 / 4096.0],
        [1900.0 / 4096.0, 1098.0 / 4096.0, 0.0],
        [3276.0 / 4096.0, 410.0 / 4096.0, 0.0],
    ];
    let gains = GAINS[tapset.min(2)];
    let (g0, g1, g2) = (g * gains[0], g * gains[1], g * gains[2]);
    for (i, d) in dst.iter_mut().enumerate() {
        let p = at + i;
        let x = |k: isize| src.get((p as isize + k) as usize).copied().unwrap_or(0.0);
        let t = t as isize;
        *d = x(0) + g0 * x(-t) + g1 * x(-t - 1) + g1 * x(-t + 1) + g2 * x(-t - 2) + g2 * x(-t + 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lpc_predicts_a_sine() {
        // (loud enough that the autocorrelation's +10 floor doesn't count) The prediction error of a sine through
        // its order-2 predictor is a small part of it
        let x: Vec<f32> = (0..1024).map(|i| 1000.0 * (i as f32 * 0.1).sin()).collect();
        let mut ac = [0.0f32; 3];
        autocorr(&x, &mut ac, None, 0, 2);
        let mut a = [0.0f32; 2];
        lpc(&mut a, &ac);
        let mut residual = x.clone();
        fir(&mut residual, &a, &mut [0.0; 2]);
        let e_x: f32 = x[2..].iter().map(|v| v * v).sum();
        let e_r: f32 = residual[2..].iter().map(|v| v * v).sum();
        assert!(e_r < e_x * 0.01, "{e_r} of {e_x} with {a:?}");
    }

    #[test]
    fn fir_then_iir_is_the_identity() {
        let x: Vec<f32> = (0..50).map(|i| ((i * 13) % 7) as f32 - 3.0).collect();
        let a = [0.5f32, -0.25, 0.125];
        let mut y = x.clone();
        fir(&mut y, &a, &mut [0.0; 3]);
        iir(&mut y, &a, &mut [0.0; 3]);
        assert!(y.iter().zip(&x).all(|(p, q)| (p - q).abs() < 1e-4));
    }

    #[test]
    fn noise_concealment_moves_the_history_along_a_frame() {
        // The frame before a concealed one stays in the history, just before it, for the post-filter and the pitch
        // search after it to read
        for lm in 0..4 {
            let n = 120 << lm;
            let mut d = CeltDecoder::new(2);
            for m in d.decode_mem.iter_mut() {
                for (i, v) in m.iter_mut().enumerate() {
                    *v = i as f32;
                }
            }
            d.loss_count = 5;
            let before = d.decode_mem.clone();
            let mut pcm = vec![0.0f32; 2 * n];
            d.decode_lost(&mut pcm, n, lm);
            for (m, b) in d.decode_mem.iter().zip(&before) {
                assert_eq!(m[..DECODE_BUFFER_SIZE - n], b[n..DECODE_BUFFER_SIZE], "lm {lm}");
            }
        }
    }

    #[test]
    fn the_pitch_search_finds_a_period() {
        // a pulse train with a period of 200 samples (at 48 kHz): 100 at the halved rate
        let x: Vec<f32> = (0..2048).map(|i| if i % 200 < 3 { 10000.0 } else { 0.0 } + ((i * 7) % 5) as f32).collect();
        let lp = pitch_downsample(&[&x], 2048);
        let found = pitch_search(&lp[360..], &lp, 2048 - 720, 620);
        let pitch = 720 - found;
        assert!(pitch % 200 <= 2 || pitch % 200 >= 198, "{pitch}");
    }
}
