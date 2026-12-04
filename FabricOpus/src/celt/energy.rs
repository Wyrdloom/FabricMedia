//! Band energies (`quant_bands.c`, RFC 6716 section 4.3.2): coarse energy predicted from the last frame and the band
//! below and read as Laplace-coded steps of 6 dB, then fine and final refinement bits, then turned into linear gains.
//! Energies are base-2 logarithms of amplitude, relative to each band's mean.

use super::tables::{E_MEANS, E_PROB_MODEL};
use super::{NB_EBANDS, exp2};
use crate::range::{RangeDecoder, laplace};
use super::rate::MAX_FINE_BITS;

const PRED_COEF: [f32; 4] = [(29440.0 / 32768.0) as f32, (26112.0 / 32768.0) as f32, (21248.0 / 32768.0) as f32, (16384.0 / 32768.0) as f32];
const BETA_COEF: [f32; 4] = [(30147.0 / 32768.0) as f32, (22282.0 / 32768.0) as f32, (12124.0 / 32768.0) as f32, (6554.0 / 32768.0) as f32];
const BETA_INTRA: f32 = (4915.0 / 32768.0) as f32;
const SMALL_ENERGY_ICDF: [u8; 3] = [2, 1, 0];

/// Reads the coarse energies of bands `start..end` into `old` (per channel, `NB_EBANDS` apart), which holds the
/// last frame's.
#[allow(clippy::too_many_arguments)]
pub fn unquant_coarse(start: usize, end: usize, old: &mut [f32], intra: bool, dec: &mut RangeDecoder, c: usize, lm: usize) {
    let prob = &E_PROB_MODEL[(lm.min(3) << 1) | usize::from(intra)];
    let mut prev = [0.0f32; 2];
    let (coef, beta) = if intra { (0.0, BETA_INTRA) } else { (PRED_COEF[lm.min(3)], BETA_COEF[lm.min(3)]) };
    let budget = dec.storage as i32 * 8;
    for i in start..end {
        for (ch, prev) in prev.iter_mut().enumerate().take(c) {
            let tell = dec.tell();
            let qi = if budget - tell >= 15 {
                let pi = 2 * i.min(20);
                laplace(dec, u32::from(prob[pi]) << 7, i32::from(prob[pi + 1]) << 6)
            } else if budget - tell >= 2 {
                let qi = dec.icdf(&SMALL_ENERGY_ICDF, 2) as i32;
                (qi >> 1) ^ -(qi & 1)
            } else if budget - tell >= 1 {
                -i32::from(dec.bit_logp(1))
            } else {
                -1
            };
            let q = qi as f32;
            let slot = &mut old[i + ch * NB_EBANDS];
            *slot = slot.max(-9.0);
            let tmp = coef * *slot + *prev + q;
            *slot = tmp;
            *prev = *prev + q - beta * q;
        }
    }
}

/// Adds the fine energy bits.
pub fn unquant_fine(start: usize, end: usize, old: &mut [f32], fine_quant: &[i32], dec: &mut RangeDecoder, c: usize) {
    for i in start..end {
        let bits = fine_quant[i];
        if bits <= 0 {
            continue;
        }
        for ch in 0..c {
            let q2 = dec.bits(bits as u32);
            let offset = (q2 as f32 + 0.5) * (1i32 << (14 - bits)) as f32 * (1.0 / 16384.0) - 0.5;
            old[i + ch * NB_EBANDS] += offset;
        }
    }
}

/// Spends the bits left over at the end of the frame on one more bit of energy for bands that can take it.
#[allow(clippy::too_many_arguments)]
pub fn unquant_finalise(start: usize, end: usize, old: &mut [f32], fine_quant: &[i32], fine_priority: &[i32], mut bits_left: i32,
    dec: &mut RangeDecoder, c: usize) {
    for prio in 0..2 {
        let mut i = start;
        while i < end && bits_left >= c as i32 {
            if fine_quant[i] >= MAX_FINE_BITS || fine_priority[i] != prio {
                i += 1;
                continue;
            }
            for ch in 0..c {
                let q2 = dec.bits(1);
                let offset = (q2 as f32 - 0.5) * (1i32 << (14 - fine_quant[i] - 1).clamp(0, 30)) as f32 * (1.0 / 16384.0);
                old[i + ch * NB_EBANDS] += offset;
                bits_left -= 1;
            }
            i += 1;
        }
    }
}

/// The linear amplitude of each band from its log energy.
pub fn log2amp(start: usize, end: usize, band_e: &mut [f32], old: &[f32], c: usize) {
    for ch in 0..c {
        for i in 0..NB_EBANDS {
            band_e[i + ch * NB_EBANDS] = if i >= start && i < end {
                let lg = old[i + ch * NB_EBANDS] + E_MEANS[i];
                // (RFC 8251 section 8: capped so the amplitude stays a finite float)
                exp2(lg.min(32.0))
            } else {
                0.0
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coarse_energy_follows_the_prediction() {
        // With every step 0 (zero bytes read 0 from the Laplace model) an inter frame keeps coef * old
        let bytes = [0u8; 40];
        let mut dec = RangeDecoder::new(&bytes);
        let mut old = [4.0f32; 2 * NB_EBANDS];
        unquant_coarse(0, NB_EBANDS, &mut old, false, &mut dec, 1, 3);
        assert!((old[0] - PRED_COEF[3] * 4.0).abs() < 1e-6, "{}", old[0]);
        assert_eq!(old[NB_EBANDS], 4.0, "the second channel's untouched");
    }

    #[test]
    fn energies_are_floored_at_minus_nine_before_prediction() {
        let bytes = [0u8; 40];
        let mut dec = RangeDecoder::new(&bytes);
        let mut old = [-30.0f32; 2 * NB_EBANDS];
        unquant_coarse(0, 1, &mut old, false, &mut dec, 1, 0);
        assert!((old[0] - PRED_COEF[0] * -9.0).abs() < 1e-6);
    }

    #[test]
    fn fine_bits_move_the_energy_within_a_step() {
        let bytes = [0xFFu8; 8];
        let mut dec = RangeDecoder::new(&bytes);
        let mut old = [0.0f32; 2 * NB_EBANDS];
        let mut fine = [0; NB_EBANDS];
        fine[0] = 2;
        unquant_fine(0, 1, &mut old, &fine, &mut dec, 1);
        // q2 = 3 of 4: (3.5) / 4 - 0.5 = 0.375
        assert!((old[0] - 0.375).abs() < 1e-6);
    }

    #[test]
    fn amplitudes_are_two_to_the_energy_plus_the_mean() {
        let mut old = [0.0f32; 2 * NB_EBANDS];
        old[1] = 1.0;
        let mut amp = [0.0f32; 2 * NB_EBANDS];
        log2amp(1, 3, &mut amp, &old, 1);
        assert_eq!(amp[0], 0.0);
        assert!((amp[1] - 2f32.powf(1.0 + E_MEANS[1])).abs() < 1e-3);
        assert_eq!(amp[3], 0.0);
        // and huge energies stay finite
        old[1] = 1e6;
        log2amp(1, 3, &mut amp, &old, 1);
        assert!(amp[1].is_finite());
    }
}
