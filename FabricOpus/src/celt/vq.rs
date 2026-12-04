//! A band's shape from its pulses (`vq.c`, RFC 6716 section 4.3.4): the pulse vector read, scaled to unit energy
//! (times the band's gain), and spread by the rotation the frame's spreading decision asks for.

use super::cwrs::decode_pulses;
use crate::range::RangeDecoder;

pub const SPREAD_NONE: i32 = 0;
pub const SPREAD_AGGRESSIVE: i32 = 3;

fn exp_rotation1(x: &mut [f32], len: usize, stride: usize, c: f32, s: f32) {
    if len <= stride {
        return;
    }
    for i in 0..len - stride {
        let x1 = x[i];
        let x2 = x[i + stride];
        x[i + stride] = c * x2 + s * x1;
        x[i] = c * x1 - s * x2;
    }
    if len < 2 * stride + 1 {
        return;
    }
    for i in (0..=len - 2 * stride - 1).rev() {
        let x1 = x[i];
        let x2 = x[i + stride];
        x[i + stride] = c * x2 + s * x1;
        x[i] = c * x1 - s * x2;
    }
}

/// The spreading rotation (`dir` -1 undoes the encoder's +1).
pub fn exp_rotation(x: &mut [f32], len: usize, dir: i32, stride: usize, k: usize, spread: i32) {
    const SPREAD_FACTOR: [usize; 3] = [15, 10, 5];
    if 2 * k >= len || spread == SPREAD_NONE || stride == 0 {
        return;
    }
    let factor = SPREAD_FACTOR[(spread - 1).clamp(0, 2) as usize];
    let gain = len as f32 / (len + factor * k) as f32;
    let theta = 0.5 * (gain * gain);
    let c = cos_norm(theta);
    let s = cos_norm(1.0 - theta);
    let mut stride2 = 0;
    if len >= 8 * stride {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * stride + (stride >> 2) < len {
            stride2 += 1;
        }
    }
    let len = len / stride;
    for i in 0..stride {
        let Some(part) = x.get_mut(i * len..(i + 1) * len) else { return };
        if dir < 0 {
            if stride2 > 0 {
                exp_rotation1(part, len, stride2, s, c);
            }
            exp_rotation1(part, len, 1, c, s);
        } else {
            exp_rotation1(part, len, 1, c, -s);
            if stride2 > 0 {
                exp_rotation1(part, len, stride2, s, -c);
            }
        }
    }
}

/// cos(x * pi / 2), as the float build works it out.
pub fn cos_norm(x: f32) -> f32 {
    (f64::from((0.5f32 * std::f32::consts::PI) * x)).cos() as f32
}

/// Bits saying which of the `b` time blocks got any pulses.
fn extract_collapse_mask(iy: &[i32], n: usize, b: usize) -> u32 {
    if b <= 1 {
        return 1;
    }
    let n0 = n / b;
    let mut mask = 0u32;
    for i in 0..b {
        if iy[i * n0..(i + 1) * n0].iter().any(|&v| v != 0) {
            mask |= 1 << i;
        }
    }
    mask
}

/// Reads `k` pulses over `n` values into `x` at energy `gain`, then undoes the spreading; returns the collapse mask.
pub fn alg_unquant(x: &mut [f32], n: usize, k: usize, spread: i32, b: usize, dec: &mut RangeDecoder, gain: f32) -> u32 {
    let mut iy = vec![0i32; n];
    decode_pulses(&mut iy, n, k, dec);
    let ryy: f32 = iy.iter().map(|&v| (v * v) as f32).sum();
    let g = gain * (1.0 / ryy.sqrt());
    for (o, &v) in x.iter_mut().zip(&iy) {
        *o = g * v as f32;
    }
    exp_rotation(x, n, -1, b, k, spread);
    extract_collapse_mask(&iy, n, b)
}

/// Scales `x` to energy `gain`.
pub fn renormalise_vector(x: &mut [f32], gain: f32) {
    let e = x.iter().fold(1e-15f32, |e, &v| e + v * v);
    let g = gain * (1.0 / e.sqrt());
    for v in x.iter_mut() {
        *v *= g;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renormalised_vectors_have_the_gain_asked_for() {
        let mut x = [3.0, 4.0, 0.0, 0.0];
        renormalise_vector(&mut x, 2.0);
        let e: f32 = x.iter().map(|v| v * v).sum();
        assert!((e.sqrt() - 2.0).abs() < 1e-6);
        assert!((x[0] / x[1] - 0.75).abs() < 1e-6);
    }

    #[test]
    fn rotation_keeps_energy_and_undoes_itself() {
        let orig: Vec<f32> = (0..32).map(|i| ((i * 7 % 11) as f32 - 5.0) / 7.0).collect();
        let mut x = orig.clone();
        exp_rotation(&mut x, 32, 1, 2, 3, 2);
        assert!(x.iter().zip(&orig).any(|(a, b)| (a - b).abs() > 1e-3), "rotated");
        let e0: f32 = orig.iter().map(|v| v * v).sum();
        let e1: f32 = x.iter().map(|v| v * v).sum();
        assert!((e0 - e1).abs() < 1e-4);
        exp_rotation(&mut x, 32, -1, 2, 3, 2);
        assert!(x.iter().zip(&orig).all(|(a, b)| (a - b).abs() < 1e-5));
    }

    #[test]
    fn the_collapse_mask_marks_blocks_with_pulses() {
        assert_eq!(extract_collapse_mask(&[0, 0, 1, 0, 0, 0, 0, -2], 8, 4), 0b1010);
        assert_eq!(extract_collapse_mask(&[0, 0, 0, 0], 4, 1), 1);
    }

    #[test]
    fn decoded_shapes_have_unit_energy() {
        let bytes = [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc];
        let mut dec = RangeDecoder::new(&bytes);
        let mut x = [0.0f32; 8];
        alg_unquant(&mut x, 8, 3, 2, 1, &mut dec, 1.0);
        let e: f32 = x.iter().map(|v| v * v).sum();
        assert!((e - 1.0).abs() < 1e-5, "{e}");
    }
}
