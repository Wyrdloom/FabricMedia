//! Building each macroblock (RFC 6386 sections 12 and 18, `predict.c`): its prediction, from the pixels already
//! decoded around it (intra) or from a reference frame moved by its motion vectors (inter), with the inverse DCT of its
//! coefficients added.
//!
//! Intra prediction sees the frame before loop filtering, with 127 above the top row and 129 left of the left column
//! (and above-left of every row but the first). Inter prediction reads past a reference frame's edges as if its edge
//! pixels went on forever.

use crate::idct::idct_add;
use crate::modes::{self, MbInfo, Mv};
use crate::picture::{Frame, Plane};

/// The luma working area: a row above (from one left of the macroblock to four right of it) and a column to the left.
const LS: usize = 21;
/// The chroma working area: a row above (from one left) and a column to the left.
const CS: usize = 9;

/// Where a macroblock is, in macroblocks.
#[derive(Clone, Copy)]
pub struct At {
    pub row: usize,
    pub col: usize,
    pub cols: usize,
}

/// Fills a working area's edges from the frame around a macroblock `n` pixels square (`fixup_left`, `fixup_above`).
fn load_edges(plane: &Plane, at: At, n: usize, stride: usize, area: &mut [u8], above_right: bool) {
    let (x, y) = (at.col * n, at.row * n);
    let w = plane.width;
    if at.row == 0 {
        area[..stride].fill(127);
    } else {
        let above = &plane.data[(y - 1) * w..y * w];
        area[0] = if at.col == 0 { 129 } else { above[x - 1] };
        area[1..=n].copy_from_slice(&above[x..x + n]);
        if above_right {
            if at.col + 1 < at.cols {
                area[n + 1..n + 5].copy_from_slice(&above[x + n..x + n + 4]);
            } else {
                // Past the right edge, the last pixel above
                area[n + 1..n + 5].fill(above[x + n - 1]);
            }
        }
    }
    for r in 0..n {
        area[(r + 1) * stride] = if at.col == 0 { 129 } else { plane.data[(y + r) * w + x - 1] };
    }
}

/// Copies a working area's `n` x `n` pixels back into the frame.
fn store(plane: &mut Plane, at: At, n: usize, stride: usize, area: &[u8]) {
    let (x, y) = (at.col * n, at.row * n);
    let w = plane.width;
    for r in 0..n {
        let from = (r + 1) * stride + 1;
        plane.data[(y + r) * w + x..][..n].copy_from_slice(&area[from..from + n]);
    }
}

/// A whole-block intra prediction of `n` x `n` pixels at `pos` in a working area (DC, V, H or TM), DC averaging only
/// the edges that are inside the frame.
fn predict_block(area: &mut [u8], pos: usize, stride: usize, n: usize, mode: u8, have_above: bool, have_left: bool) {
    let above = pos - stride;
    match mode {
        modes::V_PRED => {
            for r in 0..n {
                area.copy_within(above..above + n, pos + r * stride);
            }
        }
        modes::H_PRED => {
            for r in 0..n {
                let l = area[pos + r * stride - 1];
                area[pos + r * stride..][..n].fill(l);
            }
        }
        modes::TM_PRED => {
            let p = i32::from(area[above - 1]);
            for r in 0..n {
                let l = i32::from(area[pos + r * stride - 1]);
                for c in 0..n {
                    area[pos + r * stride + c] = (l + i32::from(area[above + c]) - p).clamp(0, 255) as u8;
                }
            }
        }
        _ => {
            let shift = n.trailing_zeros();
            let mut sum = 0u32;
            let mut count = 0;
            if have_above {
                sum += area[above..above + n].iter().map(|&p| u32::from(p)).sum::<u32>();
                count += 1;
            }
            if have_left {
                sum += (0..n).map(|r| u32::from(area[pos + r * stride - 1])).sum::<u32>();
                count += 1;
            }
            let dc = match count {
                0 => 128,
                1 => (sum + (1 << (shift - 1))) >> shift,
                _ => (sum + (1 << shift)) >> (shift + 1),
            } as u8;
            for r in 0..n {
                area[pos + r * stride..][..n].fill(dc);
            }
        }
    }
}

/// A 4x4 subblock's intra prediction at `pos` (`b_pred`'s modes).
fn predict_subblock(a: &mut [u8], pos: usize, s: usize, mode: u8) {
    let at = |a: &[u8], i: isize| i32::from(a[(pos as isize + i) as usize]);
    let st = s as isize;
    // Above (-1 is above-left, 4 to 7 above-right) and left (-1 is above-left)
    let ab = |a: &[u8], i: isize| at(a, -st + i);
    let lf = |a: &[u8], i: isize| at(a, i * st - 1);
    let avg3 = |x: i32, y: i32, z: i32| ((x + 2 * y + z + 2) >> 2) as u8;
    let avg2 = |x: i32, y: i32| ((x + y + 1) >> 1) as u8;
    let mut p = [[0u8; 4]; 4];
    match mode {
        0 => {
            // B_DC_PRED
            let sum: i32 = (0..4).map(|i| ab(a, i) + lf(a, i)).sum();
            p = [[((sum + 4) >> 3) as u8; 4]; 4];
        }
        1 => {
            // B_TM_PRED
            let c = ab(a, -1);
            for (r, row) in p.iter_mut().enumerate() {
                for (k, v) in row.iter_mut().enumerate() {
                    *v = (lf(a, r as isize) + ab(a, k as isize) - c).clamp(0, 255) as u8;
                }
            }
        }
        2 => {
            // B_VE_PRED
            let row: [u8; 4] = std::array::from_fn(|k| avg3(ab(a, k as isize - 1), ab(a, k as isize), ab(a, k as isize + 1)));
            p = [row; 4];
        }
        3 => {
            // B_HE_PRED
            let e = [ab(a, -1), lf(a, 0), lf(a, 1), lf(a, 2), lf(a, 3), lf(a, 3)];
            for (r, row) in p.iter_mut().enumerate() {
                *row = [avg3(e[r], e[r + 1], e[r + 2]); 4];
            }
        }
        4 => {
            // B_LD_PRED
            let e: [i32; 8] = std::array::from_fn(|i| ab(a, i as isize));
            for (r, row) in p.iter_mut().enumerate() {
                for (k, v) in row.iter_mut().enumerate() {
                    let i = r + k;
                    *v = if i < 6 { avg3(e[i], e[i + 1], e[i + 2]) } else { avg3(e[6], e[7], e[7]) };
                }
            }
        }
        5 => {
            // B_RD_PRED: the edge from the bottom of the left column round to the right of the row above
            let e = [lf(a, 3), lf(a, 2), lf(a, 1), lf(a, 0), ab(a, -1), ab(a, 0), ab(a, 1), ab(a, 2), ab(a, 3)];
            for (r, row) in p.iter_mut().enumerate() {
                for (k, v) in row.iter_mut().enumerate() {
                    let i = 3 - r + k;
                    *v = avg3(e[i], e[i + 1], e[i + 2]);
                }
            }
        }
        6 => {
            // B_VR_PRED
            let e = [lf(a, 3), lf(a, 2), lf(a, 1), lf(a, 0), ab(a, -1), ab(a, 0), ab(a, 1), ab(a, 2), ab(a, 3)];
            p[3][0] = avg3(e[1], e[2], e[3]);
            p[2][0] = avg3(e[2], e[3], e[4]);
            p[3][1] = avg3(e[3], e[4], e[5]);
            p[1][0] = p[3][1];
            p[2][1] = avg2(e[4], e[5]);
            p[0][0] = p[2][1];
            p[3][2] = avg3(e[4], e[5], e[6]);
            p[1][1] = p[3][2];
            p[2][2] = avg2(e[5], e[6]);
            p[0][1] = p[2][2];
            p[3][3] = avg3(e[5], e[6], e[7]);
            p[1][2] = p[3][3];
            p[2][3] = avg2(e[6], e[7]);
            p[0][2] = p[2][3];
            p[1][3] = avg3(e[6], e[7], e[8]);
            p[0][3] = avg2(e[7], e[8]);
        }
        7 => {
            // B_VL_PRED
            let e: [i32; 8] = std::array::from_fn(|i| ab(a, i as isize));
            p[0][0] = avg2(e[0], e[1]);
            p[1][0] = avg3(e[0], e[1], e[2]);
            p[2][0] = avg2(e[1], e[2]);
            p[0][1] = p[2][0];
            p[1][1] = avg3(e[1], e[2], e[3]);
            p[3][0] = p[1][1];
            p[2][1] = avg2(e[2], e[3]);
            p[0][2] = p[2][1];
            p[3][1] = avg3(e[2], e[3], e[4]);
            p[1][2] = p[3][1];
            p[2][2] = avg2(e[3], e[4]);
            p[0][3] = p[2][2];
            p[3][2] = avg3(e[3], e[4], e[5]);
            p[1][3] = p[3][2];
            // These two don't follow the pattern
            p[2][3] = avg3(e[4], e[5], e[6]);
            p[3][3] = avg3(e[5], e[6], e[7]);
        }
        8 => {
            // B_HD_PRED
            let e = [lf(a, 3), lf(a, 2), lf(a, 1), lf(a, 0), ab(a, -1), ab(a, 0), ab(a, 1), ab(a, 2), ab(a, 3)];
            p[3][0] = avg2(e[0], e[1]);
            p[3][1] = avg3(e[0], e[1], e[2]);
            p[2][0] = avg2(e[1], e[2]);
            p[3][2] = p[2][0];
            p[2][1] = avg3(e[1], e[2], e[3]);
            p[3][3] = p[2][1];
            p[2][2] = avg2(e[2], e[3]);
            p[1][0] = p[2][2];
            p[2][3] = avg3(e[2], e[3], e[4]);
            p[1][1] = p[2][3];
            p[1][2] = avg2(e[3], e[4]);
            p[0][0] = p[1][2];
            p[1][3] = avg3(e[3], e[4], e[5]);
            p[0][1] = p[1][3];
            p[0][2] = avg3(e[4], e[5], e[6]);
            p[0][3] = avg3(e[5], e[6], e[7]);
        }
        _ => {
            // B_HU_PRED
            let e = [lf(a, 0), lf(a, 1), lf(a, 2), lf(a, 3)];
            p[0][0] = avg2(e[0], e[1]);
            p[0][1] = avg3(e[0], e[1], e[2]);
            p[0][2] = avg2(e[1], e[2]);
            p[1][0] = p[0][2];
            p[0][3] = avg3(e[1], e[2], e[3]);
            p[1][1] = p[0][3];
            p[1][2] = avg2(e[2], e[3]);
            p[2][0] = p[1][2];
            p[1][3] = avg3(e[2], e[3], e[3]);
            p[2][1] = p[1][3];
            let last = e[3] as u8;
            p[2][2] = last;
            p[2][3] = last;
            p[3] = [last; 4];
        }
    }
    for (r, row) in p.iter().enumerate() {
        a[pos + r * s..pos + r * s + 4].copy_from_slice(row);
    }
}

/// Builds an intra macroblock into `frame`: its prediction with its residue added. `coeffs` already has the luma DC
/// values from the second-order block, when it has one.
pub fn intra(frame: &mut Frame, mb: &MbInfo, coeffs: &[i16; 400], at: At) {
    let mut area = [0u8; LS * 17];
    load_edges(&frame.y, at, 16, LS, &mut area, true);
    let origin = LS + 1;
    if mb.y_mode == modes::B_PRED {
        // The four pixels above-right of the macroblock serve the right column of subblocks too
        for r in [3, 7, 11] {
            area.copy_within(17..21, (r + 1) * LS + 17);
        }
        for b in 0..16 {
            let pos = origin + (b >> 2) * 4 * LS + (b & 3) * 4;
            predict_subblock(&mut area, pos, LS, mb.b_modes[b]);
            idct_add(&coeffs[b * 16..b * 16 + 16], &mut area, pos, LS);
        }
    } else {
        predict_block(&mut area, origin, LS, 16, mb.y_mode, at.row > 0, at.col > 0);
        for b in 0..16 {
            let pos = origin + (b >> 2) * 4 * LS + (b & 3) * 4;
            idct_add(&coeffs[b * 16..b * 16 + 16], &mut area, pos, LS);
        }
    }
    store(&mut frame.y, at, 16, LS, &area);
    for (plane, first) in [(&mut frame.u, 16), (&mut frame.v, 20)] {
        let mut area = [0u8; CS * 9];
        load_edges(plane, at, 8, CS, &mut area, false);
        predict_block(&mut area, CS + 1, CS, 8, mb.uv_mode, at.row > 0, at.col > 0);
        for b in 0..4 {
            let pos = CS + 1 + (b >> 1) * 4 * CS + (b & 1) * 4;
            let c = (first + b) * 16;
            idct_add(&coeffs[c..c + 16], &mut area, pos, CS);
        }
        store(plane, at, 8, CS, &area);
    }
}

/// Predicts a `w` x `h` block at (`x`, `y`) of `dst` from `src` moved by `mv` (in eighth pixels), filtered with
/// `filters` for the fraction (`predict_inter`, `predict_inter_emulated_edge`).
#[allow(clippy::too_many_arguments)]
fn inter_block(dst: &mut Plane, src: &Plane, x: usize, y: usize, w: usize, h: usize, mv: Mv, filters: &[[i32; 6]; 8]) {
    let (mvx, mvy) = (i32::from(mv.x), i32::from(mv.y));
    let sx = x as i32 + (mvx >> 3);
    let sy = y as i32 + (mvy >> 3);
    let (fx, fy) = ((mvx & 7) as usize, (mvy & 7) as usize);
    // The pixels the filters may read: two before and three after
    let (left, top) = (sx - 2, sy - 2);
    let (ww, wh) = (w + 5, h + 5);
    let mut window = [0u8; 21 * 21];
    let (data, stride, origin): (&[u8], usize, usize) = if left >= 0
        && top >= 0
        && left as usize + ww <= src.width
        && top as usize + wh <= src.height
    {
        (&src.data, src.width, (sy as usize) * src.width + sx as usize)
    } else {
        // Past an edge: the edge pixels repeat
        let max_x = src.width as i32 - 1;
        let max_y = src.height as i32 - 1;
        for r in 0..wh {
            let row = (top + r as i32).clamp(0, max_y) as usize * src.width;
            for c in 0..ww {
                window[r * ww + c] = src.data[row + (left + c as i32).clamp(0, max_x) as usize];
            }
        }
        (&window, ww, 2 * ww + 2)
    };
    let out_stride = dst.width;
    let out = &mut dst.data[y * out_stride + x..];
    match (fx, fy) {
        (0, 0) => {
            for r in 0..h {
                out[r * out_stride..r * out_stride + w].copy_from_slice(&data[origin + r * stride..origin + r * stride + w]);
            }
        }
        (_, 0) => {
            let f = &filters[fx];
            for r in 0..h {
                let row = &data[origin + r * stride - 2..origin + r * stride + w + 3];
                for (c, o) in out[r * out_stride..r * out_stride + w].iter_mut().enumerate() {
                    *o = across(f, &row[c..c + 6]);
                }
            }
        }
        (0, _) => {
            let f = &filters[fy];
            for r in 0..h {
                let top = origin + r * stride - 2 * stride;
                for (c, o) in out[r * out_stride..r * out_stride + w].iter_mut().enumerate() {
                    *o = down(f, data, top + c, stride);
                }
            }
        }
        _ => {
            // Across first, for the rows the second pass needs, then down
            let mut tmp = [0u8; 16 * 21];
            let f = &filters[fx];
            for r in 0..h + 5 {
                let start = origin + r * stride - 2 * stride - 2;
                let row = &data[start..start + w + 5];
                for (c, t) in tmp[r * 16..r * 16 + w].iter_mut().enumerate() {
                    *t = across(f, &row[c..c + 6]);
                }
            }
            let f = &filters[fy];
            for r in 0..h {
                for (c, o) in out[r * out_stride..r * out_stride + w].iter_mut().enumerate() {
                    *o = down(f, &tmp, r * 16 + c, 16);
                }
            }
        }
    }
}

/// One filtered pixel from six in a row.
#[inline(always)]
fn across(f: &[i32; 6], p: &[u8]) -> u8 {
    let sum: i32 = f.iter().zip(p).map(|(&t, &v)| t * i32::from(v)).sum();
    ((sum + 64) >> 7).clamp(0, 255) as u8
}

/// One filtered pixel from six in a column, the first at `at`.
#[inline(always)]
fn down(f: &[i32; 6], data: &[u8], at: usize, stride: usize) -> u8 {
    let mut sum = 0;
    for (k, &t) in f.iter().enumerate() {
        sum += t * i32::from(data[at + k * stride]);
    }
    ((sum + 64) >> 7).clamp(0, 255) as u8
}

/// A chroma motion vector from the average of four luma ones (`calculate_chroma_splitmv`).
fn chroma_split_mv(mvs: &[Mv; 16], b: usize, full_pixel: bool) -> Mv {
    let avg = |get: &dyn Fn(Mv) -> i16| {
        let t: i32 = [b, b + 1, b + 4, b + 5].iter().map(|&i| i32::from(get(mvs[i]))).sum();
        let t = if t < 0 { t - 4 } else { t + 4 } / 8;
        (if full_pixel { t & !7 } else { t }) as i16
    };
    Mv { x: avg(&|m| m.x), y: avg(&|m| m.y) }
}

/// Builds an inter macroblock into `frame` from `reference`: its prediction with its residue added.
pub fn inter(frame: &mut Frame, reference: &Frame, mb: &MbInfo, coeffs: &[i16; 400], at: At, filters: &[[i32; 6]; 8], full_pixel: bool) {
    let (x, y) = (at.col * 16, at.row * 16);
    if mb.y_mode == modes::SPLITMV {
        for (b, &mv) in mb.mvs.iter().enumerate() {
            let (bx, by) = (x + (b & 3) * 4, y + (b >> 2) * 4);
            inter_block(&mut frame.y, &reference.y, bx, by, 4, 4, mv, filters);
        }
    } else {
        inter_block(&mut frame.y, &reference.y, x, y, 16, 16, mb.mv, filters);
    }
    let w = frame.y.width;
    for b in 0..16 {
        idct_add(&coeffs[b * 16..b * 16 + 16], &mut frame.y.data, (y + (b >> 2) * 4) * w + x + (b & 3) * 4, w);
    }
    let (cx, cy) = (at.col * 8, at.row * 8);
    let chroma: [Mv; 4] = if mb.y_mode == modes::SPLITMV {
        [0, 2, 8, 10].map(|b| chroma_split_mv(&mb.mvs, b, full_pixel))
    } else {
        let half = |v: i16| {
            let v = i32::from(v);
            let v = (v + if v < 0 { -1 } else { 1 }) / 2;
            (if full_pixel { v & !7 } else { v }) as i16
        };
        [Mv { x: half(mb.mv.x), y: half(mb.mv.y) }; 4]
    };
    for (dst, src, first) in [(&mut frame.u, &reference.u, 16), (&mut frame.v, &reference.v, 20)] {
        if mb.y_mode == modes::SPLITMV {
            for (b, &mv) in chroma.iter().enumerate() {
                inter_block(dst, src, cx + (b & 1) * 4, cy + (b >> 1) * 4, 4, 4, mv, filters);
            }
        } else {
            inter_block(dst, src, cx, cy, 8, 8, chroma[0], filters);
        }
        let w = dst.width;
        for b in 0..4 {
            let c = (first + b) * 16;
            idct_add(&coeffs[c..c + 16], &mut dst.data, (cy + (b >> 1) * 4) * w + cx + (b & 1) * 4, w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tables::{BILINEAR_FILTERS, SIXTAP_FILTERS};

    fn area_with(above: &[u8], left: &[u8; 4], above_left: u8) -> ([u8; 9 * 5], usize) {
        let mut a = [0u8; 9 * 5];
        a[0] = above_left;
        a[1..1 + above.len()].copy_from_slice(above);
        for r in 0..4 {
            a[(r + 1) * 9] = left[r];
        }
        (a, 10)
    }

    fn block(a: &[u8], pos: usize, s: usize) -> [[u8; 4]; 4] {
        std::array::from_fn(|r| std::array::from_fn(|c| a[pos + r * s + c]))
    }

    #[test]
    fn subblock_modes_follow_the_rfc() {
        let above = [10, 20, 30, 40, 50, 60, 70, 80];
        let left = [12, 22, 32, 42];
        // B_DC_PRED: (sum of 4 above + 4 left + 4) >> 3
        let (mut a, pos) = area_with(&above, &left, 5);
        predict_subblock(&mut a, pos, 9, 0);
        assert_eq!(block(&a, pos, 9), [[26; 4]; 4]);
        // B_VE_PRED: each column smoothed with its neighbours above
        let (mut a, pos) = area_with(&above, &left, 0);
        predict_subblock(&mut a, pos, 9, 2);
        assert_eq!(block(&a, pos, 9)[3], [10, 20, 30, 40]);
        // B_LD_PRED: down and to the left from above and above-right, the last one 80 weighted thrice
        let (mut a, pos) = area_with(&above, &left, 0);
        predict_subblock(&mut a, pos, 9, 4);
        assert_eq!(block(&a, pos, 9)[0], [20, 30, 40, 50]);
        assert_eq!(block(&a, pos, 9)[3][3], ((70 + 80 * 3 + 2) >> 2) as u8);
        // B_HU_PRED: up from the left column, ending in the last left pixel
        let (mut a, pos) = area_with(&above, &left, 0);
        predict_subblock(&mut a, pos, 9, 9);
        assert_eq!(block(&a, pos, 9), [[17, 22, 27, 32], [27, 32, 37, 40], [37, 40, 42, 42], [42; 4]]);
        // B_TM_PRED: left + above - above-left, clamped
        let (mut a, pos) = area_with(&[250, 0, 0, 0], &[100, 0, 0, 0], 10);
        predict_subblock(&mut a, pos, 9, 1);
        assert_eq!(block(&a, pos, 9)[0], [255, 90, 90, 90]);
        assert_eq!(block(&a, pos, 9)[1], [240, 0, 0, 0]);
    }

    #[test]
    fn block_dc_averages_only_the_edges_inside_the_frame() {
        let mut a = [0u8; CS * 9];
        a[1..9].fill(100);
        for r in 0..8 {
            a[(r + 1) * CS] = 50;
        }
        predict_block(&mut a, CS + 1, CS, 8, modes::DC_PRED, true, true);
        assert_eq!(a[CS + 1], 75);
        predict_block(&mut a, CS + 1, CS, 8, modes::DC_PRED, true, false);
        assert_eq!(a[CS + 1], 100);
        predict_block(&mut a, CS + 1, CS, 8, modes::DC_PRED, false, true);
        assert_eq!(a[CS + 1], 50);
        predict_block(&mut a, CS + 1, CS, 8, modes::DC_PRED, false, false);
        assert_eq!(a[CS + 1], 128);
    }

    #[test]
    fn the_first_macroblock_sees_127_above_and_129_left() {
        let mut f = Frame::new(2, 2);
        let mb = MbInfo { y_mode: modes::TM_PRED, uv_mode: modes::V_PRED, ..MbInfo::default() };
        intra(&mut f, &mb, &[0; 400], At { row: 0, col: 0, cols: 2 });
        // TM: 129 + 127 - 127
        assert!(f.y.data[..16].iter().all(|&p| p == 129));
        assert!(f.u.data[..8].iter().all(|&p| p == 127));
        // H on the next row, first column: 129
        let mb = MbInfo { y_mode: modes::H_PRED, uv_mode: modes::H_PRED, ..MbInfo::default() };
        intra(&mut f, &mb, &[0; 400], At { row: 1, col: 0, cols: 2 });
        assert_eq!(f.y.data[16 * 32], 129);
    }

    #[test]
    fn inter_blocks_filter_and_repeat_edges() {
        let mut src = Frame::new(1, 1);
        for (i, p) in src.y.data.iter_mut().enumerate() {
            *p = (i % 16 * 10) as u8;
        }
        let mut dst = Frame::new(1, 1);
        // A whole-pixel move left by 2 copies, the left edge repeating
        inter_block(&mut dst.y, &src.y, 0, 0, 4, 4, Mv { x: -16, y: 0 }, &SIXTAP_FILTERS);
        assert_eq!(&dst.y.data[..4], &[0, 0, 0, 10]);
        // Half a pixel right with the bilinear filter: the average of each pair
        inter_block(&mut dst.y, &src.y, 4, 0, 4, 4, Mv { x: 4, y: 0 }, &BILINEAR_FILTERS);
        assert_eq!(&dst.y.data[4..8], &[45, 55, 65, 75]);
        // The six-tap filter at half a pixel on a straight ramp lands half way too
        inter_block(&mut dst.y, &src.y, 4, 4, 4, 4, Mv { x: 4, y: 4 }, &SIXTAP_FILTERS);
        assert_eq!(&dst.y.data[4 * 16 + 4..4 * 16 + 8], &[45, 55, 65, 75]);
        // Far outside the frame: every pixel is the nearest edge pixel
        inter_block(&mut dst.y, &src.y, 0, 0, 4, 4, Mv { x: 30000, y: -30000 }, &SIXTAP_FILTERS);
        assert_eq!(&dst.y.data[..4], &[150; 4]);
    }

    #[test]
    fn chroma_vectors_round_away_from_zero() {
        let mut mvs = [Mv::ZERO; 16];
        for i in [0, 1, 4, 5] {
            mvs[i] = Mv { x: 3, y: -3 };
        }
        // (12 + 4) / 8 = 2, (-12 - 4) / 8 = -2
        assert_eq!(chroma_split_mv(&mvs, 0, false), Mv { x: 2, y: -2 });
        for i in [0, 1, 4, 5] {
            mvs[i] = Mv { x: 20, y: -20 };
        }
        // 84 / 8 = 10, full pixel 8; -84 / 8 = -10, full pixel -16
        assert_eq!(chroma_split_mv(&mvs, 0, true), Mv { x: 8, y: -16 });
    }
}
