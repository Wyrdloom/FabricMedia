//! A macroblock's DCT coefficients (RFC 6386 section 13, `tokens.c`): 25 blocks of 16 (16 luma, 4 + 4 chroma, and the
//! second-order luma DC block when the macroblock has one), each a run of tokens read with probabilities chosen by
//! block type, position band and whether the neighbouring blocks had anything in them, then dequantized.

use crate::bool_decoder::BoolDecoder;
use crate::header::Dequant;
use crate::tables;

/// Probabilities for one block type, by band, context and tree node.
type TypeProbs = [[[u8; 11]; 3]; 8];

// Block types
const Y_AFTER_Y2: usize = 0;
const Y2: usize = 1;
const CHROMA: usize = 2;
const Y_WITH_DC: usize = 3;

/// Whether each block along a macroblock's edge had coefficients: 4 luma, 2 + 2 chroma and the second-order block.
pub type Context = [bool; 9];

/// The extra bits of a category token: its base value, then its bits, most significant first.
fn extra(d: &mut BoolDecoder, base: i32, probs: &[u8]) -> i32 {
    let mut v = 0;
    for &p in probs {
        v = (v << 1) | i32::from(d.read(p));
    }
    base + v
}

/// Reads one block's tokens into `out` (dequantized, in raster order), from position `first`. Returns the position
/// after the last token read (`first` when there was nothing).
fn read_block(d: &mut BoolDecoder, probs: &TypeProbs, context: usize, first: usize, dq: [i32; 2], out: &mut [i16]) -> usize {
    let mut n = first;
    let mut p = &probs[usize::from(tables::BANDS[n])][context];
    loop {
        if !d.read(p[0]) {
            return n; // end of block
        }
        while !d.read(p[1]) {
            // A zero, which no end of block can follow
            n += 1;
            if n == 16 {
                return 16;
            }
            p = &probs[usize::from(tables::BANDS[n])][0];
        }
        let v = if !d.read(p[2]) {
            1
        } else if !d.read(p[3]) {
            if !d.read(p[4]) { 2 } else if !d.read(p[5]) { 3 } else { 4 }
        } else if !d.read(p[6]) {
            if !d.read(p[7]) { extra(d, 5, &tables::CAT1_PROBS) } else { extra(d, 7, &tables::CAT2_PROBS) }
        } else if !d.read(p[8]) {
            if !d.read(p[9]) { extra(d, 11, &tables::CAT3_PROBS) } else { extra(d, 19, &tables::CAT4_PROBS) }
        } else if !d.read(p[10]) {
            extra(d, 35, &tables::CAT5_PROBS)
        } else {
            extra(d, 67, &tables::CAT6_PROBS)
        };
        let signed = if d.bit() { -v } else { v };
        // Stored as 16 bits, as the reference decoder and libvpx store them
        out[usize::from(tables::ZIGZAG[n])] = (signed * dq[usize::from(n > 0)]) as i16;
        n += 1;
        if n == 16 {
            return 16;
        }
        p = &probs[usize::from(tables::BANDS[n])][if v > 1 { 2 } else { 1 }];
    }
}

/// Reads a macroblock's coefficients into `coeffs` (25 blocks of 16, cleared first), updating the contexts to the left
/// and above. Returns whether there was anything in them.
pub fn read_macroblock(
    d: &mut BoolDecoder,
    probs: &[TypeProbs; 4],
    left: &mut Context,
    above: &mut Context,
    has_y2: bool,
    dq: &Dequant,
    coeffs: &mut [i16; 400],
) -> bool {
    coeffs.fill(0);
    let mut any = false;
    let (y_type, first) = if has_y2 {
        let ctx = usize::from(left[8]) + usize::from(above[8]);
        let n = read_block(d, &probs[Y2], ctx, 0, dq.y2, &mut coeffs[384..400]);
        let nonzero = n > 0;
        left[8] = nonzero;
        above[8] = nonzero;
        any |= nonzero;
        (Y_AFTER_Y2, 1)
    } else {
        (Y_WITH_DC, 0)
    };
    for b in 0..16 {
        let ctx = usize::from(left[b >> 2]) + usize::from(above[b & 3]);
        let n = read_block(d, &probs[y_type], ctx, first, dq.y1, &mut coeffs[b * 16..b * 16 + 16]);
        let nonzero = n > first;
        left[b >> 2] = nonzero;
        above[b & 3] = nonzero;
        any |= nonzero;
    }
    for b in 16..24 {
        // U's 2x2 blocks use contexts 4 and 5, V's 6 and 7
        let base = if b < 20 { 4 } else { 6 };
        let i = b - if b < 20 { 16 } else { 20 };
        let (l, a) = (base + (i >> 1), base + (i & 1));
        let ctx = usize::from(left[l]) + usize::from(above[a]);
        let n = read_block(d, &probs[CHROMA], ctx, 0, dq.uv, &mut coeffs[b * 16..b * 16 + 16]);
        let nonzero = n > 0;
        left[l] = nonzero;
        above[a] = nonzero;
        any |= nonzero;
    }
    any
}

/// A macroblock without coefficients clears its contexts, but the second-order one only when it would have one.
pub fn skip_macroblock(left: &mut Context, above: &mut Context, has_y2: bool) {
    let n = if has_y2 { 9 } else { 8 };
    left[..n].fill(false);
    above[..n].fill(false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bool_decoder::writer::Writer;
    use crate::header::Probs;

    #[test]
    fn an_empty_stream_reads_empty_blocks() {
        // Zero bits: every block ends at once
        let probs = Probs::default();
        let mut d = BoolDecoder::new(&[]);
        let (mut left, mut above) = ([true; 9], [true; 9]);
        let mut coeffs = [7i16; 400];
        let dq = Dequant { y1: [4, 4], y2: [8, 8], uv: [4, 4] };
        assert!(!read_macroblock(&mut d, &probs.coeff, &mut left, &mut above, true, &dq, &mut coeffs));
        assert_eq!(coeffs, [0; 400]);
        assert_eq!((left, above), ([false; 9], [false; 9]));
    }

    #[test]
    fn written_tokens_read_into_their_places() {
        // With every probability 128 the context doesn't change what's written
        let probs = [[[[128u8; 11]; 3]; 8]; 4];
        let mut w = Writer::new();
        fn put(w: &mut Writer, bits: &[bool]) {
            bits.iter().for_each(|&b| w.write(128, b));
        }
        // Position 0: three (not end, not zero, not one, low, not two, three), positive
        put(&mut w, &[true, true, true, false, true, false, false]);
        // Position 1: zero (not end, zero), then position 2 (no end check after a zero): one, negative
        put(&mut w, &[true, false, true, false, true]);
        // Position 3: end of block
        put(&mut w, &[false]);
        // A second block: the largest token (category 6) with all its extra bits set, negative, then a full block
        // of ones to the end
        put(&mut w, &[true, true, true, true, true, true, true]);
        for &p in &tables::CAT6_PROBS {
            w.write(p, true);
        }
        put(&mut w, &[true]);
        for _ in 1..16 {
            put(&mut w, &[true, true, false, false]);
        }
        let data = w.finish();
        let mut d = BoolDecoder::new(&data);
        let mut out = [0i16; 16];
        assert_eq!(read_block(&mut d, &probs[CHROMA], 0, 0, [10, 2], &mut out), 3);
        assert_eq!(out[0], 30, "DC dequantized by its factor");
        assert_eq!(out[usize::from(tables::ZIGZAG[2])], -2, "AC by its own");
        assert_eq!(out.iter().filter(|&&v| v != 0).count(), 2);
        let mut out = [0i16; 16];
        assert_eq!(read_block(&mut d, &probs[CHROMA], 0, 0, [1, 2], &mut out), 16);
        assert_eq!(out[0], -(67 + 2047));
        assert!(out[1..].iter().all(|&v| v == 2));
    }

    #[test]
    fn skipping_keeps_the_second_order_context_when_there_is_none() {
        let (mut left, mut above) = ([true; 9], [true; 9]);
        skip_macroblock(&mut left, &mut above, false);
        assert_eq!(left, [false, false, false, false, false, false, false, false, true]);
        skip_macroblock(&mut left, &mut above, true);
        assert_eq!(above, [false; 9]);
    }
}
