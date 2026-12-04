//! The loop filter (RFC 6386 section 15, `dixie_loopfilter.c`): once a frame is built, the edges between its
//! macroblocks, and between the subblocks of those with coefficients or split modes, are smoothed where they look like
//! blocking rather than real edges. The normal filter does luma and chroma; the simple one only luma.

use crate::header::{LoopFilter, Segmentation};
use crate::modes::{self, MbGrid, MbInfo};
use crate::picture::{Frame, Plane};

#[inline]
fn s8(x: i32) -> i32 {
    x.clamp(-128, 127)
}

#[inline]
fn u8c(x: i32) -> u8 {
    x.clamp(0, 255) as u8
}

/// One line of pixels across an edge: `p3 p2 p1 p0 | q0 q1 q2 q3`, `step` apart, q0 at `at`.
struct Line<'a> {
    d: &'a mut [u8],
    at: usize,
    step: usize,
}

impl Line<'_> {
    #[inline]
    fn p(&self, i: usize) -> i32 {
        i32::from(self.d[self.at - (i + 1) * self.step])
    }

    #[inline]
    fn q(&self, i: usize) -> i32 {
        i32::from(self.d[self.at + i * self.step])
    }

    #[inline]
    fn set_p(&mut self, i: usize, v: i32) {
        self.d[self.at - (i + 1) * self.step] = u8c(v);
    }

    #[inline]
    fn set_q(&mut self, i: usize, v: i32) {
        self.d[self.at + i * self.step] = u8c(v);
    }

    fn simple_threshold(&self, limit: i32) -> bool {
        (self.p(0) - self.q(0)).abs() * 2 + ((self.p(1) - self.q(1)).abs() >> 1) <= limit
    }

    fn normal_threshold(&self, edge: i32, interior: i32) -> bool {
        self.simple_threshold(2 * edge + interior)
            && (self.p(3) - self.p(2)).abs() <= interior
            && (self.p(2) - self.p(1)).abs() <= interior
            && (self.p(1) - self.p(0)).abs() <= interior
            && (self.q(3) - self.q(2)).abs() <= interior
            && (self.q(2) - self.q(1)).abs() <= interior
            && (self.q(1) - self.q(0)).abs() <= interior
    }

    fn high_edge_variance(&self, threshold: i32) -> bool {
        (self.p(1) - self.p(0)).abs() > threshold || (self.q(1) - self.q(0)).abs() > threshold
    }

    /// The filter of the simple filter, and of subblock edges (`filter_common`).
    fn common(&mut self, use_outer_taps: bool) {
        let (p1, p0, q0, q1) = (self.p(1), self.p(0), self.q(0), self.q(1));
        let mut a = 3 * (q0 - p0);
        if use_outer_taps {
            a += s8(p1 - q1);
        }
        let a = s8(a);
        let f1 = (a + 4).min(127) >> 3;
        let f2 = (a + 3).min(127) >> 3;
        self.set_p(0, p0 + f2);
        self.set_q(0, q0 - f1);
        if !use_outer_taps {
            let a = (f1 + 1) >> 1;
            self.set_p(1, p1 + a);
            self.set_q(1, q1 - a);
        }
    }

    /// The wider filter of macroblock edges (`filter_mb_edge`).
    fn mb_edge(&mut self) {
        let (p2, p1, p0, q0, q1, q2) = (self.p(2), self.p(1), self.p(0), self.q(0), self.q(1), self.q(2));
        let w = s8(s8(p1 - q1) + 3 * (q0 - p0));
        let a = (27 * w + 63) >> 7;
        self.set_p(0, p0 + a);
        self.set_q(0, q0 - a);
        let a = (18 * w + 63) >> 7;
        self.set_p(1, p1 + a);
        self.set_q(1, q1 - a);
        let a = (9 * w + 63) >> 7;
        self.set_p(2, p2 + a);
        self.set_q(2, q2 - a);
    }
}

/// How strongly one macroblock's edges are filtered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Strength {
    level: i32,
    interior: i32,
    hev_threshold: i32,
}

/// The filter level for a macroblock from the frame's, its segment's and the deltas for its reference frame and
/// mode, and the limits that follow from it (`calculate_filter_parameters`).
fn strength(lf: &LoopFilter, seg: &Segmentation, mb: &MbInfo, key_frame: bool) -> Strength {
    let mut level = lf.level;
    if seg.enabled {
        let s = usize::from(mb.segment & 3);
        level = if seg.absolute { seg.filter[s] } else { level + seg.filter[s] };
        level = level.clamp(0, 63);
    }
    if lf.deltas_enabled {
        level += lf.ref_deltas[usize::from(mb.ref_frame & 3)];
        if mb.ref_frame == modes::INTRA_FRAME {
            if mb.y_mode == modes::B_PRED {
                level += lf.mode_deltas[0];
            }
        } else if mb.y_mode == modes::ZEROMV {
            level += lf.mode_deltas[1];
        } else if mb.y_mode == modes::SPLITMV {
            level += lf.mode_deltas[3];
        } else {
            level += lf.mode_deltas[2];
        }
        level = level.clamp(0, 63);
    }
    let mut interior = level;
    if lf.sharpness > 0 {
        interior >>= if lf.sharpness > 4 { 2 } else { 1 };
        interior = interior.min(9 - lf.sharpness);
    }
    let interior = interior.max(1);
    let mut hev_threshold = i32::from(level >= 15);
    if level >= 40 {
        hev_threshold += 1;
    }
    if level >= 20 && !key_frame {
        hev_threshold += 1;
    }
    Strength { level, interior, hev_threshold }
}

/// Filters `count` lines across a macroblock edge starting at `at`, the lines `along` apart and their pixels `step`.
fn mb_edge(p: &mut Plane, at: usize, step: usize, along: usize, count: usize, s: Strength) {
    for i in 0..count {
        let mut line = Line { d: &mut p.data, at: at + i * along, step };
        if line.normal_threshold(s.level + 2, s.interior) {
            if line.high_edge_variance(s.hev_threshold) {
                line.common(true);
            } else {
                line.mb_edge();
            }
        }
    }
}

fn subblock_edge(p: &mut Plane, at: usize, step: usize, along: usize, count: usize, s: Strength) {
    for i in 0..count {
        let mut line = Line { d: &mut p.data, at: at + i * along, step };
        if line.normal_threshold(s.level, s.interior) {
            let hev = line.high_edge_variance(s.hev_threshold);
            line.common(hev);
        }
    }
}

fn simple_edge(p: &mut Plane, at: usize, step: usize, along: usize, limit: i32) {
    for i in 0..16 {
        let mut line = Line { d: &mut p.data, at: at + i * along, step };
        if line.simple_threshold(limit) {
            line.common(true);
        }
    }
}

/// Filters a whole frame, macroblock by macroblock in raster order (`vp8_dixie_loopfilter_process_row`).
pub fn filter_frame(frame: &mut Frame, grid: &MbGrid, lf: &LoopFilter, seg: &Segmentation, key_frame: bool) {
    let (yw, cw) = (frame.y.width, frame.u.width);
    for row in 0..grid.rows {
        for col in 0..grid.cols {
            let mb = grid.get(row, col);
            let s = strength(lf, seg, mb, key_frame);
            if s.level == 0 {
                continue;
            }
            let inner = mb.has_coeffs || mb.y_mode == modes::SPLITMV || mb.y_mode == modes::B_PRED;
            let y = row * 16 * yw + col * 16;
            if lf.simple {
                let mb_limit = (s.level + 2) * 2 + s.interior;
                let b_limit = s.level * 2 + s.interior;
                if col > 0 {
                    simple_edge(&mut frame.y, y, 1, yw, mb_limit);
                }
                if inner {
                    for k in [4, 8, 12] {
                        simple_edge(&mut frame.y, y + k, 1, yw, b_limit);
                    }
                }
                if row > 0 {
                    simple_edge(&mut frame.y, y, yw, 1, mb_limit);
                }
                if inner {
                    for k in [4, 8, 12] {
                        simple_edge(&mut frame.y, y + k * yw, yw, 1, b_limit);
                    }
                }
                continue;
            }
            let c = row * 8 * cw + col * 8;
            if col > 0 {
                mb_edge(&mut frame.y, y, 1, yw, 16, s);
                mb_edge(&mut frame.u, c, 1, cw, 8, s);
                mb_edge(&mut frame.v, c, 1, cw, 8, s);
            }
            if inner {
                for k in [4, 8, 12] {
                    subblock_edge(&mut frame.y, y + k, 1, yw, 16, s);
                }
                subblock_edge(&mut frame.u, c + 4, 1, cw, 8, s);
                subblock_edge(&mut frame.v, c + 4, 1, cw, 8, s);
            }
            if row > 0 {
                mb_edge(&mut frame.y, y, yw, 1, 16, s);
                mb_edge(&mut frame.u, c, cw, 1, 8, s);
                mb_edge(&mut frame.v, c, cw, 1, 8, s);
            }
            if inner {
                for k in [4, 8, 12] {
                    subblock_edge(&mut frame.y, y + k * yw, yw, 1, 16, s);
                }
                subblock_edge(&mut frame.u, c + 4 * cw, cw, 1, 8, s);
                subblock_edge(&mut frame.v, c + 4 * cw, cw, 1, 8, s);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_follows_segments_deltas_and_sharpness() {
        let lf = LoopFilter { level: 30, sharpness: 0, ..LoopFilter::default() };
        let seg = Segmentation::default();
        let mb = MbInfo::default();
        assert_eq!(strength(&lf, &seg, &mb, true), Strength { level: 30, interior: 30, hev_threshold: 1 });
        assert_eq!(strength(&lf, &seg, &mb, false).hev_threshold, 2);
        // Sharpness 5 quarters the interior limit, at most 9 - 5
        let lf5 = LoopFilter { sharpness: 5, ..lf.clone() };
        assert_eq!(strength(&lf5, &seg, &mb, true).interior, 4);
        // An absolute segment level, then deltas for golden and ZEROMV, clamped
        let seg = Segmentation { enabled: true, absolute: true, filter: [0, 50, 0, 0], ..Segmentation::default() };
        let lf = LoopFilter { deltas_enabled: true, ref_deltas: [0, 0, 10, 0], mode_deltas: [0, 8, 0, 0], ..lf };
        let mb = MbInfo { segment: 1, ref_frame: modes::GOLDEN_FRAME, y_mode: modes::ZEROMV, ..MbInfo::default() };
        let s = strength(&lf, &seg, &mb, false);
        assert_eq!((s.level, s.hev_threshold), (63, 3));
    }

    #[test]
    fn a_small_step_is_smoothed_and_a_big_one_kept() {
        // p3..p0 = 60, q0..q3 = 70: within the limits, so the macroblock filter smooths it
        let mut d = [60, 60, 60, 60, 70, 70, 70, 70];
        let mut line = Line { d: &mut d, at: 4, step: 1 };
        assert!(line.normal_threshold(12, 10));
        assert!(!line.high_edge_variance(0));
        line.mb_edge();
        // w = (p1 - q1) + 3 * (q0 - p0) = 20: a = (27 * 20 + 63) >> 7 = 4, (18 * 20 + 63) >> 7 = 3, (9 * 20 + 63) >> 7 = 1
        assert_eq!(d, [60, 61, 63, 64, 66, 67, 69, 70]);
        // A real edge of 100 is past the limit
        let d = [0, 0, 0, 0, 100, 100, 100, 100];
        let mut d2 = d;
        let line = Line { d: &mut d2, at: 4, step: 1 };
        assert!(!line.normal_threshold(12, 10));
    }

    #[test]
    fn the_common_filter_adjusts_inner_pixels() {
        // Subblock filter without high variance: p0, q0 by f, then p1, q1 by half f
        let mut d = [50, 50, 50, 50, 58, 58, 58, 58];
        let mut line = Line { d: &mut d, at: 4, step: 1 };
        line.common(false);
        // a = 24: f1 = 28 >> 3 = 3, f2 = 27 >> 3 = 3, then (3 + 1) >> 1 = 2
        assert_eq!(d, [50, 50, 52, 53, 55, 56, 58, 58]);
    }
}
