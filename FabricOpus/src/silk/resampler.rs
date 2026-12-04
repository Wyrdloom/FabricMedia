//! SILK's resampler from its internal rate (8, 12 or 16 kHz) up to 48 kHz (`resampler.c`,
//! `resampler_private_IIR_FIR.c`, `resampler_private_up2_HQ.c`): a delay to line the rates up, 2x upsampling by
//! all-pass filters, then fractional interpolation with a 12-phase FIR. With RFC 8251's fix to its buffer.

use super::macros::{rshift_round, sat16, smlabb, smlawb, smulbb, smulwb, smulww};
use super::tables::{RESAMPLER_FRAC_FIR_12, RESAMPLER_UP2_HQ_0, RESAMPLER_UP2_HQ_1};

const ORDER_FIR_12: usize = 8;
const BATCH_MS: i32 = 10;

#[derive(Clone, Debug)]
pub struct Resampler {
    s_iir: [i32; 6],
    s_fir: [i16; ORDER_FIR_12],
    delay_buf: [i16; 48],
    batch_size: i32,
    inv_ratio_q16: i32,
    fs_in_khz: i32,
    input_delay: usize,
}

impl Resampler {
    /// A resampler from `fs_in` (8000, 12000 or 16000) to 48 kHz.
    pub fn new(fs_in: i32) -> Resampler {
        let fs_out = 48000;
        let input_delay = match fs_in {
            8000 => 0,
            12000 => 4,
            _ => 7,
        };
        let fs_in = if matches!(fs_in, 8000 | 12000 | 16000) { fs_in } else { 16000 };
        let up2x = 1;
        let mut inv_ratio_q16 = ((fs_in << (14 + up2x)) / fs_out) << 2;
        while smulww(inv_ratio_q16, fs_out) < fs_in << up2x {
            inv_ratio_q16 += 1;
        }
        Resampler {
            fs_in_khz: fs_in / 1000,
            batch_size: fs_in / 1000 * BATCH_MS,
            inv_ratio_q16,
            input_delay,
            ..Resampler::default()
        }
    }
}

impl Default for Resampler {
    fn default() -> Resampler {
        Resampler {
            s_iir: [0; 6],
            s_fir: [0; ORDER_FIR_12],
            delay_buf: [0; 48],
            batch_size: 0,
            inv_ratio_q16: 0,
            fs_in_khz: 0,
            input_delay: 0,
        }
    }
}

impl Resampler {
    fn up2_hq(s: &mut [i32; 6], out: &mut [i16], input: &[i16]) {
        for (k, &x) in input.iter().enumerate() {
            let in32 = i32::from(x) << 10;
            let mut section = |s0: usize, coefs: &[i16; 3]| -> i32 {
                let y = in32.wrapping_sub(s[s0]);
                let xx = smulwb(y, i32::from(coefs[0]));
                let out1 = s[s0].wrapping_add(xx);
                s[s0] = in32.wrapping_add(xx);
                let y = out1.wrapping_sub(s[s0 + 1]);
                let xx = smulwb(y, i32::from(coefs[1]));
                let out2 = s[s0 + 1].wrapping_add(xx);
                s[s0 + 1] = out1.wrapping_add(xx);
                let y = out2.wrapping_sub(s[s0 + 2]);
                let xx = smlawb(y, y, i32::from(coefs[2]));
                let out1 = s[s0 + 2].wrapping_add(xx);
                s[s0 + 2] = out2.wrapping_add(xx);
                out1
            };
            let even = section(0, &RESAMPLER_UP2_HQ_0);
            let odd = section(3, &RESAMPLER_UP2_HQ_1);
            if let Some(o) = out.get_mut(2 * k) {
                *o = sat16(rshift_round(even, 10)) as i16;
            }
            if let Some(o) = out.get_mut(2 * k + 1) {
                *o = sat16(rshift_round(odd, 10)) as i16;
            }
        }
    }

    fn iir_fir(&mut self, out: &mut Vec<i16>, input: &[i16]) {
        let max_batch = self.batch_size.max(1) as usize;
        let mut buf = vec![0i16; 2 * max_batch + ORDER_FIR_12];
        buf[..ORDER_FIR_12].copy_from_slice(&self.s_fir);
        let inc = self.inv_ratio_q16.max(1);
        let mut rest = input;
        let mut n_in;
        loop {
            n_in = rest.len().min(max_batch);
            Self::up2_hq(&mut self.s_iir, &mut buf[ORDER_FIR_12..ORDER_FIR_12 + 2 * n_in], &rest[..n_in]);
            let max_index_q16 = (n_in as i32) << 17;
            let mut index_q16 = 0;
            while index_q16 < max_index_q16 {
                let table_index = smulwb(index_q16 & 0xFFFF, 12) as usize;
                let p = (index_q16 >> 16) as usize;
                let b = &buf[p..p + 8];
                let f = &RESAMPLER_FRAC_FIR_12[table_index.min(11)];
                let g = &RESAMPLER_FRAC_FIR_12[11 - table_index.min(11)];
                let mut res = smulbb(i32::from(b[0]), i32::from(f[0]));
                res = smlabb(res, i32::from(b[1]), i32::from(f[1]));
                res = smlabb(res, i32::from(b[2]), i32::from(f[2]));
                res = smlabb(res, i32::from(b[3]), i32::from(f[3]));
                res = smlabb(res, i32::from(b[4]), i32::from(g[3]));
                res = smlabb(res, i32::from(b[5]), i32::from(g[2]));
                res = smlabb(res, i32::from(b[6]), i32::from(g[1]));
                res = smlabb(res, i32::from(b[7]), i32::from(g[0]));
                out.push(sat16(rshift_round(res, 15)) as i16);
                index_q16 += inc;
            }
            rest = &rest[n_in..];
            if !rest.is_empty() {
                buf.copy_within(n_in << 1..(n_in << 1) + ORDER_FIR_12, 0);
            } else {
                break;
            }
        }
        self.s_fir.copy_from_slice(&buf[n_in << 1..(n_in << 1) + ORDER_FIR_12]);
    }

    /// Resamples `input` (at least 1 ms) to 48 kHz, appending to `out`.
    pub fn process(&mut self, out: &mut Vec<i16>, input: &[i16]) {
        let fs_in = self.fs_in_khz as usize;
        if input.len() < fs_in {
            return;
        }
        let n_samples = fs_in - self.input_delay;
        self.delay_buf[self.input_delay..fs_in].copy_from_slice(&input[..n_samples]);
        let delayed: Vec<i16> = self.delay_buf[..fs_in].to_vec();
        self.iir_fir(out, &delayed);
        self.iir_fir(out, &input[n_samples..input.len() - self.input_delay]);
        let tail = &input[input.len() - self.input_delay..];
        self.delay_buf[..self.input_delay].copy_from_slice(tail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rate_comes_out_three_six_or_four_times_as_long() {
        for (rate, factor) in [(8000, 6), (12000, 4), (16000, 3)] {
            let mut r = Resampler::new(rate);
            let input = vec![0i16; rate as usize / 50];
            let mut out = Vec::new();
            r.process(&mut out, &input);
            assert_eq!(out.len(), input.len() * factor, "{rate}");
        }
    }

    #[test]
    fn a_sine_keeps_its_level_and_frequency() {
        let rate = 16000;
        let mut r = Resampler::new(rate);
        let mut out = Vec::new();
        for frame in 0..10 {
            let input: Vec<i16> = (0..320)
                .map(|i| ((2.0 * std::f64::consts::PI * 1000.0 * (frame * 320 + i) as f64 / f64::from(rate)).sin() * 10000.0) as i16)
                .collect();
            r.process(&mut out, &input);
        }
        // past the start, the output is a 1 kHz sine at 48 kHz: a period of 48 samples, amplitude about 10000
        let tail = &out[960 * 5..];
        let peak = tail.iter().map(|v| i32::from(*v).abs()).max().unwrap_or(0);
        assert!((9000..11000).contains(&peak), "{peak}");
        let crossings = tail.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        assert_eq!(crossings, tail.len() / 48);
    }
}
