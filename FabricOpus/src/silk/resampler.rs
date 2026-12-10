//! SILK's resampler from its internal rate (8, 12 or 16 kHz) to the decoder's output rate (8, 12, 16, 24 or 48 kHz)
//! (`resampler.c`, `resampler_private_IIR_FIR.c`, `resampler_private_up2_HQ.c`, `resampler_private_down_FIR.c`,
//! `resampler_private_AR2.c`): a delay to line the rates up, then a copy (the same rate), 2x upsampling by all-pass
//! filters (twice the rate), those followed by fractional interpolation with a 12-phase FIR (other rates up), or a
//! second-order filter and a polyphase FIR (rates down). With RFC 8251's fix to its buffer.

use super::macros::{rshift_round, sat16, smlabb, smlawb, smulbb, smulwb, smulww};
use super::tables::{RESAMPLER_1_2_COEFS, RESAMPLER_2_3_COEFS, RESAMPLER_3_4_COEFS, RESAMPLER_FRAC_FIR_12, RESAMPLER_UP2_HQ_0, RESAMPLER_UP2_HQ_1};

const ORDER_FIR_12: usize = 8;
const DOWN_ORDER_FIR0: usize = 18;
const DOWN_ORDER_FIR1: usize = 24;
const BATCH_MS: i32 = 10;

/// The samples of delay that line each internal rate (rows: 8, 12, 16 kHz) up with each output rate (columns: 8, 12,
/// 16, 24, 48 kHz) (`delay_matrix_dec`).
const DELAY: [[usize; 5]; 3] = [[4, 0, 2, 0, 0], [0, 9, 4, 7, 4], [0, 3, 12, 7, 7]];

/// The rates SILK decodes to.
pub const OUTPUT_RATES: [i32; 5] = [8000, 12000, 16000, 24000, 48000];

/// How the rates are changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Kind {
    /// The same rate.
    #[default]
    Copy,
    /// Twice the rate.
    Up2,
    /// Up by another ratio.
    IirFir,
    /// Down: 3/4, 2/3 or 1/2, the FIR's phases, order and filter.
    DownFir { fracs: i32, order: usize, coefs: &'static [i16] },
}

#[derive(Clone, Debug)]
pub struct Resampler {
    kind: Kind,
    s_iir: [i32; 6],
    s_fir: [i16; ORDER_FIR_12],
    s_fir_down: [i32; DOWN_ORDER_FIR1],
    delay_buf: [i16; 48],
    batch_size: i32,
    inv_ratio_q16: i32,
    fs_in_khz: i32,
    input_delay: usize,
}

impl Resampler {
    /// A resampler from `fs_in` (8000, 12000 or 16000) to `fs_out` (one of [`OUTPUT_RATES`]); another rate is taken
    /// as the nearest above it.
    pub fn new(fs_in: i32, fs_out: i32) -> Resampler {
        let fs_in = [8000, 12000, 16000].into_iter().find(|&r| r >= fs_in).unwrap_or(16000);
        let fs_out = OUTPUT_RATES.into_iter().find(|&r| r >= fs_out).unwrap_or(48000);
        let row = (fs_in / 4000 - 2) as usize;
        let column = OUTPUT_RATES.iter().position(|&r| r == fs_out).unwrap_or(4);
        let mut up2x = 0;
        let kind = if fs_out > fs_in {
            if fs_out == 2 * fs_in {
                Kind::Up2
            } else {
                up2x = 1;
                Kind::IirFir
            }
        } else if fs_out < fs_in {
            if 4 * fs_out == 3 * fs_in {
                Kind::DownFir { fracs: 3, order: DOWN_ORDER_FIR0, coefs: &RESAMPLER_3_4_COEFS }
            } else if 3 * fs_out == 2 * fs_in {
                Kind::DownFir { fracs: 2, order: DOWN_ORDER_FIR0, coefs: &RESAMPLER_2_3_COEFS }
            } else {
                Kind::DownFir { fracs: 1, order: DOWN_ORDER_FIR1, coefs: &RESAMPLER_1_2_COEFS }
            }
        } else {
            Kind::Copy
        };
        let mut inv_ratio_q16 = ((fs_in << (14 + up2x)) / fs_out) << 2;
        while smulww(inv_ratio_q16, fs_out) < fs_in << up2x {
            inv_ratio_q16 += 1;
        }
        Resampler {
            kind,
            fs_in_khz: fs_in / 1000,
            batch_size: fs_in / 1000 * BATCH_MS,
            inv_ratio_q16,
            input_delay: DELAY[row][column],
            ..Resampler::default()
        }
    }
}

impl Default for Resampler {
    fn default() -> Resampler {
        Resampler {
            kind: Kind::Copy,
            s_iir: [0; 6],
            s_fir: [0; ORDER_FIR_12],
            s_fir_down: [0; DOWN_ORDER_FIR1],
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

    /// A second-order filter (`silk_resampler_private_AR2`): `input` into `out` in Q8.
    fn ar2(s: &mut [i32; 6], out_q8: &mut [i32], input: &[i16], a_q14: &[i16]) {
        for (o, &x) in out_q8.iter_mut().zip(input) {
            let out32 = s[0].wrapping_add(i32::from(x) << 8);
            *o = out32;
            let out32 = out32 << 2;
            s[0] = smlawb(s[1], out32, i32::from(a_q14[0]));
            s[1] = smulwb(out32, i32::from(a_q14[1]));
        }
    }

    fn down_fir(&mut self, out: &mut Vec<i16>, input: &[i16], fracs: i32, order: usize, coefs: &'static [i16]) {
        let max_batch = self.batch_size.max(1) as usize;
        let mut buf = vec![0i32; max_batch + order];
        buf[..order].copy_from_slice(&self.s_fir_down[..order]);
        let fir = &coefs[2..];
        let inc = self.inv_ratio_q16.max(1);
        let mut rest = input;
        let mut n_in;
        loop {
            n_in = rest.len().min(max_batch);
            Self::ar2(&mut self.s_iir, &mut buf[order..order + n_in], &rest[..n_in], coefs);
            let max_index_q16 = (n_in as i32) << 16;
            let mut index_q16 = 0;
            while index_q16 < max_index_q16 {
                let b = &buf[(index_q16 >> 16) as usize..];
                let res_q6 = if order == DOWN_ORDER_FIR0 {
                    let phase = smulwb(index_q16 & 0xFFFF, fracs) as usize;
                    let half = DOWN_ORDER_FIR0 / 2;
                    let f = &fir[half * phase..];
                    let g = &fir[half * (fracs as usize - 1 - phase)..];
                    let mut res = smulwb(b[0], i32::from(f[0]));
                    for k in 1..half {
                        res = smlawb(res, b[k], i32::from(f[k]));
                    }
                    for k in 0..half {
                        res = smlawb(res, b[DOWN_ORDER_FIR0 - 1 - k], i32::from(g[k]));
                    }
                    res
                } else {
                    let mut res = smulwb(b[0].wrapping_add(b[DOWN_ORDER_FIR1 - 1]), i32::from(fir[0]));
                    for k in 1..DOWN_ORDER_FIR1 / 2 {
                        res = smlawb(res, b[k].wrapping_add(b[DOWN_ORDER_FIR1 - 1 - k]), i32::from(fir[k]));
                    }
                    res
                };
                out.push(sat16(rshift_round(res_q6, 6)) as i16);
                index_q16 += inc;
            }
            rest = &rest[n_in..];
            if rest.len() > 1 {
                buf.copy_within(n_in..n_in + order, 0);
            } else {
                break;
            }
        }
        self.s_fir_down[..order].copy_from_slice(&buf[n_in..n_in + order]);
    }

    fn run(&mut self, out: &mut Vec<i16>, input: &[i16]) {
        match self.kind {
            Kind::Copy => out.extend_from_slice(input),
            Kind::Up2 => {
                let at = out.len();
                out.resize(at + 2 * input.len(), 0);
                Self::up2_hq(&mut self.s_iir, &mut out[at..], input);
            }
            Kind::IirFir => self.iir_fir(out, input),
            Kind::DownFir { fracs, order, coefs } => self.down_fir(out, input, fracs, order, coefs),
        }
    }

    /// Resamples `input` (at least 1 ms) to the output rate, appending to `out`.
    pub fn process(&mut self, out: &mut Vec<i16>, input: &[i16]) {
        let fs_in = self.fs_in_khz as usize;
        if input.len() < fs_in {
            return;
        }
        let n_samples = fs_in - self.input_delay;
        self.delay_buf[self.input_delay..fs_in].copy_from_slice(&input[..n_samples]);
        let delayed: Vec<i16> = self.delay_buf[..fs_in].to_vec();
        self.run(out, &delayed);
        self.run(out, &input[n_samples..input.len() - self.input_delay]);
        let tail = &input[input.len() - self.input_delay..];
        self.delay_buf[..self.input_delay].copy_from_slice(tail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rate_comes_out_as_long_as_the_output_rate_makes_it() {
        for rate in [8000, 12000, 16000] {
            for out_rate in OUTPUT_RATES {
                let mut r = Resampler::new(rate, out_rate);
                let input = vec![0i16; rate as usize / 50];
                let mut out = Vec::new();
                r.process(&mut out, &input);
                assert_eq!(out.len(), out_rate as usize / 50, "{rate} to {out_rate}");
            }
        }
    }

    #[test]
    fn a_sine_keeps_its_level_and_frequency_at_every_rate() {
        for rate in [8000, 12000, 16000] {
            for out_rate in OUTPUT_RATES {
                let mut r = Resampler::new(rate, out_rate);
                let mut out = Vec::new();
                let n = rate as usize / 50;
                for frame in 0..10 {
                    // 500 Hz: below every rate's limit
                    let input: Vec<i16> = (0..n)
                        .map(|i| ((2.0 * std::f64::consts::PI * 500.0 * (frame * n + i) as f64 / f64::from(rate)).sin() * 10000.0) as i16)
                        .collect();
                    r.process(&mut out, &input);
                }
                // past the start, a 500 Hz sine at the output rate: about 10000 at its peaks, a period of rate/500
                let tail = &out[out_rate as usize / 10..];
                let peak = tail.iter().map(|v| i32::from(*v).abs()).max().unwrap_or(0);
                assert!((9000..11000).contains(&peak), "{rate} to {out_rate}: {peak}");
                let crossings = tail.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
                assert_eq!(crossings, tail.len() * 500 / out_rate as usize, "{rate} to {out_rate}");
            }
        }
    }
}
