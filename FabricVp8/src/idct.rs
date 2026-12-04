//! The inverse transforms (RFC 6386 section 14, `idct_add.c`): the inverse Walsh-Hadamard transform that gives a
//! macroblock's luma DC values from its second-order block, and the inverse DCT whose result is added to a 4x4 block's
//! prediction. Intermediate values are kept as 16 bits, as the reference decoder keeps them.

const COS_PI8_SQRT2_MINUS1: i32 = 20091;
const SIN_PI8_SQRT2: i32 = 35468;

/// The inverse Walsh-Hadamard transform of a second-order block (`vp8_dixie_walsh`).
pub fn iwht(input: &[i16], output: &mut [i16; 16]) {
    let mut tmp = [0i16; 16];
    for i in 0..4 {
        let ip = |k: usize| i32::from(input[i + k]);
        let a1 = ip(0) + ip(12);
        let b1 = ip(4) + ip(8);
        let c1 = ip(4) - ip(8);
        let d1 = ip(0) - ip(12);
        tmp[i] = (a1 + b1) as i16;
        tmp[4 + i] = (c1 + d1) as i16;
        tmp[8 + i] = (a1 - b1) as i16;
        tmp[12 + i] = (d1 - c1) as i16;
    }
    for i in 0..4 {
        let ip = |k: usize| i32::from(tmp[4 * i + k]);
        let a1 = ip(0) + ip(3);
        let b1 = ip(1) + ip(2);
        let c1 = ip(1) - ip(2);
        let d1 = ip(0) - ip(3);
        output[4 * i] = ((a1 + b1 + 3) >> 3) as i16;
        output[4 * i + 1] = ((c1 + d1 + 3) >> 3) as i16;
        output[4 * i + 2] = ((a1 - b1 + 3) >> 3) as i16;
        output[4 * i + 3] = ((d1 - c1 + 3) >> 3) as i16;
    }
}

#[inline]
fn mul_sin(x: i32) -> i32 {
    (x * SIN_PI8_SQRT2) >> 16
}

#[inline]
fn mul_cos(x: i32) -> i32 {
    x + ((x * COS_PI8_SQRT2_MINUS1) >> 16)
}

/// Adds the inverse DCT of `coeffs` to the 4x4 block at `at` in `pixels` (`vp8_dixie_idct_add`).
pub fn idct_add(coeffs: &[i16], pixels: &mut [u8], at: usize, stride: usize) {
    if coeffs[1..16].iter().all(|&c| c == 0) {
        // Only DC: the same value for each pixel, as the full transform gives
        let dc = (i32::from(coeffs[0]) + 4) >> 3;
        if dc != 0 {
            for r in 0..4 {
                for p in &mut pixels[at + r * stride..at + r * stride + 4] {
                    *p = (i32::from(*p) + dc).clamp(0, 255) as u8;
                }
            }
        }
        return;
    }
    idct_add_full(coeffs, pixels, at, stride);
}

/// The whole transform, which `idct_add` skips when there's only DC.
fn idct_add_full(coeffs: &[i16], pixels: &mut [u8], at: usize, stride: usize) {
    let mut tmp = [0i16; 16];
    for i in 0..4 {
        let ip = |k: usize| i32::from(coeffs[i + k]);
        let a1 = ip(0) + ip(8);
        let b1 = ip(0) - ip(8);
        let c1 = mul_sin(ip(4)) - mul_cos(ip(12));
        let d1 = mul_cos(ip(4)) + mul_sin(ip(12));
        tmp[i] = (a1 + d1) as i16;
        tmp[12 + i] = (a1 - d1) as i16;
        tmp[4 + i] = (b1 + c1) as i16;
        tmp[8 + i] = (b1 - c1) as i16;
    }
    for r in 0..4 {
        let ip = |k: usize| i32::from(tmp[4 * r + k]);
        let a1 = ip(0) + ip(2);
        let b1 = ip(0) - ip(2);
        let c1 = mul_sin(ip(1)) - mul_cos(ip(3));
        let d1 = mul_cos(ip(1)) + mul_sin(ip(3));
        let row = &mut pixels[at + r * stride..at + r * stride + 4];
        let add = |p: u8, v: i32| (i32::from(p) + ((v + 4) >> 3)).clamp(0, 255) as u8;
        row[0] = add(row[0], a1 + d1);
        row[3] = add(row[3], a1 - d1);
        row[1] = add(row[1], b1 + c1);
        row[2] = add(row[2], b1 - c1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dc_only_walsh_block_spreads_evenly() {
        let mut input = [0i16; 16];
        input[0] = 80;
        let mut out = [0i16; 16];
        iwht(&input, &mut out);
        assert_eq!(out, [10; 16]);
        // (x + 3) >> 3 rounds: 13 -> 2
        input[0] = 13;
        iwht(&input, &mut out);
        assert_eq!(out, [2; 16]);
    }

    #[test]
    fn walsh_of_a_known_block() {
        // Worked by hand from the RFC's two passes: one coefficient in row 0, column 1
        let mut input = [0i16; 16];
        input[1] = 16;
        let mut out = [0i16; 16];
        iwht(&input, &mut out);
        // First pass leaves 16 in column 1 of every row; the second gives (+16, +16, -16, -16) + 3 >> 3 per row
        assert_eq!(&out[..4], &[2, 2, -2, -2]);
        assert_eq!(&out[12..], &[2, 2, -2, -2]);
    }

    #[test]
    fn idct_of_known_blocks() {
        // DC only: (dc + 4) >> 3 added to every pixel, and clamped
        let mut px = [100u8; 16];
        let mut c = [0i16; 16];
        c[0] = 80;
        idct_add(&c, &mut px, 0, 4);
        assert_eq!(px, [110; 16]);
        let mut px = [250u8; 16];
        idct_add(&c, &mut px, 0, 4);
        assert_eq!(px, [255; 16]);
        // The first AC coefficient across: worked from the RFC's formula. Column pass keeps 100 in row 0, column 1;
        // the row pass gives c1 = 100 * 35468 >> 16 = 54, d1 = 100 + (100 * 20091 >> 16) = 130, so row 0 is
        // (130 + 4) >> 3, (54 + 4) >> 3, (-54 + 4) >> 3, (-130 + 4) >> 3 and the other rows the same (they're copies).
        let mut c = [0i16; 16];
        c[1] = 100;
        let mut px = [128u8; 16];
        idct_add(&c, &mut px, 0, 4);
        // The column pass copies it to every row
        for r in 0..4 {
            assert_eq!(&px[r * 4..r * 4 + 4], &[128 + 16, 128 + 7, 128 - 7, 128 - 16], "row {r}");
        }
    }

    #[test]
    fn the_full_transform_agrees_with_the_dc_shortcut() {
        for dc in [-2000i16, -9, -5, -4, -1, 0, 3, 4, 77, 2047] {
            let mut c = [0i16; 16];
            c[0] = dc;
            let mut short = [120u8; 16];
            idct_add(&c, &mut short, 0, 4);
            let mut full = [120u8; 16];
            idct_add_full(&c, &mut full, 0, 4);
            assert_eq!(short, full, "dc {dc}");
        }
    }
}
