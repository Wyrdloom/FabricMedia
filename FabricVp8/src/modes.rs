//! Each macroblock's modes and motion vectors (RFC 6386 sections 10 to 17, `modemv.c`): its segment, whether it has
//! coefficients, intra modes (with each subblock's on a key frame read in the context of its neighbours), or the
//! reference frame, inter mode and motion vectors found from its neighbours' (split into 2, 4 or 16 when it's split).

use crate::bool_decoder::BoolDecoder;
use crate::header::{FrameProbs, Probs, Segmentation};
use crate::tables;

// Macroblock luma modes
pub const DC_PRED: u8 = 0;
pub const V_PRED: u8 = 1;
pub const H_PRED: u8 = 2;
pub const TM_PRED: u8 = 3;
pub const B_PRED: u8 = 4;
pub const NEARESTMV: u8 = 5;
pub const NEARMV: u8 = 6;
pub const ZEROMV: u8 = 7;
pub const NEWMV: u8 = 8;
pub const SPLITMV: u8 = 9;

// Subblock intra modes
pub const B_DC_PRED: u8 = 0;
pub const B_TM_PRED: u8 = 1;
pub const B_VE_PRED: u8 = 2;
pub const B_HE_PRED: u8 = 3;

// Split motion vector references
const LEFT4X4: u8 = 10;
const ABOVE4X4: u8 = 11;
const ZERO4X4: u8 = 12;

// Reference frames
pub const INTRA_FRAME: u8 = 0;
pub const LAST_FRAME: u8 = 1;
pub const GOLDEN_FRAME: u8 = 2;
pub const ALTREF_FRAME: u8 = 3;

/// A motion vector in eighths of a luma pixel (quarter pixels, doubled, as the reference decoder keeps them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mv {
    pub x: i16,
    pub y: i16,
}

impl Mv {
    pub const ZERO: Mv = Mv { x: 0, y: 0 };

    fn is_zero(self) -> bool {
        self == Mv::ZERO
    }
}

/// What's read for one macroblock.
#[derive(Clone, Copy, Debug)]
pub struct MbInfo {
    pub y_mode: u8,
    pub uv_mode: u8,
    pub segment: u8,
    pub ref_frame: u8,
    /// The frame says this macroblock has no coefficients.
    pub skip: bool,
    /// Its coefficients, once read, had something in them.
    pub has_coeffs: bool,
    pub mv: Mv,
    /// Each subblock's intra mode (the macroblock's mode as a subblock mode when it isn't B_PRED).
    pub b_modes: [u8; 16],
    /// Each subblock's motion vector (the macroblock's when it isn't split).
    pub mvs: [Mv; 16],
}

impl Default for MbInfo {
    fn default() -> MbInfo {
        MbInfo {
            y_mode: DC_PRED,
            uv_mode: DC_PRED,
            segment: 0,
            ref_frame: INTRA_FRAME,
            skip: false,
            has_coeffs: false,
            mv: Mv::ZERO,
            b_modes: [B_DC_PRED; 16],
            mvs: [Mv::ZERO; 16],
        }
    }
}

/// The macroblocks' info, with a border row above and column to the left that stay as `MbInfo::default()`.
pub struct MbGrid {
    pub cols: usize,
    pub rows: usize,
    cells: Vec<MbInfo>,
}

impl MbGrid {
    pub fn new(cols: usize, rows: usize) -> MbGrid {
        MbGrid { cols, rows, cells: vec![MbInfo::default(); (cols + 1) * (rows + 1)] }
    }

    /// The index of the macroblock at `row`, `col` (either may be -1, the border).
    #[inline]
    pub fn index(&self, row: isize, col: isize) -> usize {
        ((row + 1) as usize) * (self.cols + 1) + (col + 1) as usize
    }

    pub fn get(&self, row: usize, col: usize) -> &MbInfo {
        &self.cells[self.index(row as isize, col as isize)]
    }

    pub fn set_has_coeffs(&mut self, row: usize, col: usize, has: bool) {
        let at = self.index(row as isize, col as isize);
        self.cells[at].has_coeffs = has;
    }
}

/// What the modes of a frame are read with.
pub struct ModeContext<'a> {
    pub key_frame: bool,
    pub segmentation: &'a Segmentation,
    pub probs: &'a Probs,
    pub frame_probs: &'a FrameProbs,
    pub sign_bias: [bool; 4],
}

/// The bounds a near motion vector is clamped to: one macroblock past the frame's edges, in eighth pixels.
struct Bounds {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
}

fn clamp_mv(mv: Mv, b: &Bounds) -> Mv {
    let x = i32::from(mv.x);
    let y = i32::from(mv.y);
    Mv { x: x.clamp(b.left, b.right.max(b.left)) as i16, y: y.clamp(b.top, b.bottom.max(b.top)) as i16 }
}

/// Reads one row of macroblocks' modes (`vp8_dixie_modemv_process_row`).
pub fn read_row(d: &mut BoolDecoder, ctx: &ModeContext, grid: &mut MbGrid, row: usize) {
    let cols = grid.cols;
    let mut bounds = Bounds {
        left: -(1 << 7),
        right: (cols as i32) << 7,
        top: -(((row + 1) as i32) << 7),
        bottom: ((grid.rows - row) as i32) << 7,
    };
    for col in 0..cols {
        let at = grid.index(row as isize, col as isize);
        let mut mb = grid.cells[at];
        if ctx.segmentation.update_map {
            let p = &ctx.segmentation.tree_probs;
            mb.segment = if d.read(p[0]) { 2 + u8::from(d.read(p[2])) } else { u8::from(d.read(p[1])) };
        } else if ctx.key_frame {
            mb.segment = 0;
        }
        mb.skip = match ctx.frame_probs.skip {
            Some(p) => d.read(p),
            None => false,
        };
        if ctx.key_frame {
            let above = grid.cells[grid.index(row as isize - 1, col as isize)];
            let left = grid.cells[at - 1];
            read_kf_modes(d, &mut mb, &above, &left);
        } else if d.read(ctx.frame_probs.intra) {
            let above = grid.cells[grid.index(row as isize - 1, col as isize)];
            let above_left = grid.cells[grid.index(row as isize - 1, col as isize - 1)];
            let left = grid.cells[at - 1];
            read_inter_modes(d, ctx, &mut mb, [&above, &left, &above_left], &bounds);
        } else {
            read_intra_modes(d, ctx.probs, &mut mb);
        }
        grid.cells[at] = mb;
        bounds.left -= 16 << 3;
        bounds.right -= 16 << 3;
    }
}

/// A macroblock mode as the subblock mode its neighbours' contexts see.
fn as_b_mode(y_mode: u8) -> u8 {
    match y_mode {
        V_PRED => B_VE_PRED,
        H_PRED => B_HE_PRED,
        TM_PRED => B_TM_PRED,
        _ => B_DC_PRED,
    }
}

fn read_kf_modes(d: &mut BoolDecoder, mb: &mut MbInfo, above: &MbInfo, left: &MbInfo) {
    let y_mode = d.tree(&tables::KF_Y_MODE_TREE, &tables::KF_Y_MODE_PROBS);
    if y_mode == B_PRED {
        for b in 0..16 {
            let a = if b < 4 { above.b_modes[b + 12] } else { mb.b_modes[b - 4] };
            let l = if b & 3 == 0 { left.b_modes[b + 3] } else { mb.b_modes[b - 1] };
            mb.b_modes[b] = d.tree(&tables::B_MODE_TREE, &tables::KF_B_MODE_PROBS[usize::from(a)][usize::from(l)]);
        }
    } else {
        mb.b_modes = [as_b_mode(y_mode); 16];
    }
    mb.uv_mode = d.tree(&tables::UV_MODE_TREE, &tables::KF_UV_MODE_PROBS);
    mb.y_mode = y_mode;
    mb.mv = Mv::ZERO;
    mb.mvs = [Mv::ZERO; 16];
    mb.ref_frame = INTRA_FRAME;
}

fn read_intra_modes(d: &mut BoolDecoder, probs: &Probs, mb: &mut MbInfo) {
    let y_mode = d.tree(&tables::Y_MODE_TREE, &probs.y_mode);
    if y_mode == B_PRED {
        for m in &mut mb.b_modes {
            *m = d.tree(&tables::B_MODE_TREE, &tables::B_MODE_PROBS);
        }
    } else {
        mb.b_modes = [as_b_mode(y_mode); 16];
    }
    mb.uv_mode = d.tree(&tables::UV_MODE_TREE, &probs.uv_mode);
    mb.y_mode = y_mode;
    mb.mv = Mv::ZERO;
    mb.mvs = [Mv::ZERO; 16];
    mb.ref_frame = INTRA_FRAME;
}

/// One motion vector component (`read_mv_component`), in eighth pixels.
fn read_mv_component(d: &mut BoolDecoder, p: &[u8; 19]) -> i32 {
    const IS_SHORT: usize = 0;
    const SIGN: usize = 1;
    const SHORT: usize = 2;
    const BITS: usize = 9;
    let mut x: i32;
    if d.read(p[IS_SHORT]) {
        x = 0;
        for i in 0..3 {
            x += i32::from(d.read(p[BITS + i])) << i;
        }
        for i in (4..10).rev() {
            x += i32::from(d.read(p[BITS + i])) << i;
        }
        if x & 0xfff0 == 0 || d.read(p[BITS + 3]) {
            x += 8;
        }
    } else {
        x = i32::from(d.tree(&tables::SMALL_MV_TREE, &p[SHORT..SHORT + 7]));
    }
    if x != 0 && d.read(p[SIGN]) {
        x = -x;
    }
    x << 1
}

fn read_mv(d: &mut BoolDecoder, probs: &[[u8; 19]; 2]) -> Mv {
    let y = read_mv_component(d, &probs[0]);
    let x = read_mv_component(d, &probs[1]);
    Mv { x: x as i16, y: y as i16 }
}

fn add_mv(a: Mv, b: Mv) -> Mv {
    Mv { x: a.x.wrapping_add(b.x), y: a.y.wrapping_add(b.y) }
}

/// A neighbour's motion vector, turned around when its reference frame's sign bias differs from ours.
fn biased(neighbour: &MbInfo, sign_bias: &[bool; 4], ref_frame: u8) -> Mv {
    let mv = neighbour.mv;
    if sign_bias[usize::from(neighbour.ref_frame & 3)] != sign_bias[usize::from(ref_frame & 3)] {
        Mv { x: mv.x.wrapping_neg(), y: mv.y.wrapping_neg() }
    } else {
        mv
    }
}

/// The best, nearest and near motion vectors from the neighbours above, to the left and above-left, and how often each
/// was seen (`find_near_mvs`).
fn find_near_mvs(ref_frame: u8, neighbours: [&MbInfo; 3], sign_bias: &[bool; 4]) -> ([Mv; 3], [usize; 4]) {
    let [above, left, above_left] = neighbours;
    let mut mvs = [Mv::ZERO; 4];
    let mut cnt = [0usize; 4];
    let mut at = 0;
    for (n, weight) in [(above, 2), (left, 2), (above_left, 1)] {
        if n.ref_frame == INTRA_FRAME {
            continue;
        }
        if n.mv.is_zero() {
            cnt[0] += weight;
            continue;
        }
        let mv = biased(n, sign_bias, ref_frame);
        // Above's is always taken; the others only when they differ from the last one taken
        if at == 0 || mv != mvs[at] {
            at += 1;
            mvs[at] = mv;
        }
        cnt[at] += weight;
    }
    // If there are three different ones, above-left's may join the nearest
    if cnt[3] != 0 && mvs[3] == mvs[1] {
        cnt[1] += 1;
    }
    cnt[3] = usize::from(above.y_mode == SPLITMV) * 2 + usize::from(left.y_mode == SPLITMV) * 2 + usize::from(above_left.y_mode == SPLITMV);
    if cnt[2] > cnt[1] {
        cnt.swap(1, 2);
        mvs.swap(1, 2);
    }
    if cnt[1] >= cnt[0] {
        mvs[0] = mvs[1];
    }
    ([mvs[0], mvs[1], mvs[2]], cnt)
}

fn read_inter_modes(d: &mut BoolDecoder, ctx: &ModeContext, mb: &mut MbInfo, neighbours: [&MbInfo; 3], bounds: &Bounds) {
    mb.ref_frame = if d.read(ctx.frame_probs.last) { GOLDEN_FRAME + u8::from(d.read(ctx.frame_probs.golden)) } else { LAST_FRAME };
    let (near, cnt) = find_near_mvs(mb.ref_frame, neighbours, &ctx.sign_bias);
    let probs = [
        tables::MV_COUNTS_TO_PROBS[cnt[0].min(5)][0],
        tables::MV_COUNTS_TO_PROBS[cnt[1].min(5)][1],
        tables::MV_COUNTS_TO_PROBS[cnt[2].min(5)][2],
        tables::MV_COUNTS_TO_PROBS[cnt[3].min(5)][3],
    ];
    mb.y_mode = d.tree(&tables::MV_REF_TREE, &probs);
    mb.uv_mode = mb.y_mode;
    mb.b_modes = [B_DC_PRED; 16];
    match mb.y_mode {
        NEARESTMV => mb.mv = clamp_mv(near[1], bounds),
        NEARMV => mb.mv = clamp_mv(near[2], bounds),
        ZEROMV => mb.mv = Mv::ZERO,
        NEWMV => {
            let best = clamp_mv(near[0], bounds);
            mb.mv = add_mv(read_mv(d, &ctx.probs.mv), best);
        }
        _ => {
            let best = clamp_mv(near[0], bounds);
            read_split_mv(d, ctx, mb, neighbours[0], neighbours[1], best);
            mb.mv = mb.mvs[15];
            return;
        }
    }
    mb.mvs = [mb.mv; 16];
}

/// A split macroblock's motion vectors (`decode_split_mv`): how it's split, then each part's vector, from the one to
/// its left or above, zero, or a new one added to the best.
fn read_split_mv(d: &mut BoolDecoder, ctx: &ModeContext, mb: &mut MbInfo, above: &MbInfo, left: &MbInfo, best: Mv) {
    let partitioning = usize::from(d.tree(&tables::SPLIT_MV_TREE, &tables::SPLIT_MV_PROBS)).min(3);
    let parts = &tables::MV_PARTITIONS[partitioning];
    let count = parts.iter().copied().max().unwrap_or(0);
    for part in 0..=count {
        let Some(first) = parts.iter().position(|&p| p == part) else { continue };
        let left_mv = if first & 3 == 0 { left.mvs[first + 3] } else { mb.mvs[first - 1] };
        let above_mv = if first < 4 { above.mvs[first + 12] } else { mb.mvs[first - 4] };
        let context = if left_mv == above_mv {
            if left_mv.is_zero() { 4 } else { 3 }
        } else if above_mv.is_zero() {
            2
        } else if left_mv.is_zero() {
            1
        } else {
            0
        };
        let mv = match d.tree(&tables::SUBMV_REF_TREE, &tables::SUBMV_REF_PROBS[context]) {
            LEFT4X4 => left_mv,
            ABOVE4X4 => above_mv,
            ZERO4X4 => Mv::ZERO,
            _ => add_mv(read_mv(d, &ctx.probs.mv), best),
        };
        for (b, &p) in parts.iter().enumerate().skip(first) {
            if p == part {
                mb.mvs[b] = mv;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inter(mv: (i16, i16), ref_frame: u8) -> MbInfo {
        let mv = Mv { x: mv.0, y: mv.1 };
        MbInfo { y_mode: NEWMV, ref_frame, mv, mvs: [mv; 16], ..MbInfo::default() }
    }

    #[test]
    fn near_mvs_count_their_neighbours() {
        let bias = [false; 4];
        // All three the same: one vector, seen 2 + 2 + 1 times
        let a = inter((8, -4), LAST_FRAME);
        let (mvs, cnt) = find_near_mvs(LAST_FRAME, [&a, &a, &a], &bias);
        assert_eq!(mvs, [Mv { x: 8, y: -4 }, Mv { x: 8, y: -4 }, Mv::ZERO]);
        assert_eq!(cnt, [0, 5, 0, 0]);
        // Intra neighbours count for nothing; zero vectors count toward zero
        let z = inter((0, 0), LAST_FRAME);
        let i = MbInfo::default();
        let (mvs, cnt) = find_near_mvs(LAST_FRAME, [&z, &i, &a], &bias);
        assert_eq!(cnt, [2, 1, 0, 0]);
        assert_eq!(mvs[0], Mv::ZERO, "zero is the best, seen more often");
        assert_eq!(mvs[1], Mv { x: 8, y: -4 });
        // Different vectors, with near seen more often than nearest swapping them
        let b = inter((2, 2), LAST_FRAME);
        let (mvs, cnt) = find_near_mvs(LAST_FRAME, [&a, &b, &b], &bias);
        assert_eq!(cnt, [0, 3, 2, 0]);
        assert_eq!(&mvs[1..], &[Mv { x: 2, y: 2 }, Mv { x: 8, y: -4 }]);
        // A golden neighbour with the opposite sign bias is turned around
        let g = inter((6, 2), GOLDEN_FRAME);
        let (mvs, _) = find_near_mvs(LAST_FRAME, [&g, &i, &i], &[false, false, true, false]);
        assert_eq!(mvs[1], Mv { x: -6, y: -2 });
        // Split neighbours are counted for SPLITMV's probability
        let s = MbInfo { y_mode: SPLITMV, ..inter((2, 2), LAST_FRAME) };
        let (_, cnt) = find_near_mvs(LAST_FRAME, [&s, &s, &s], &bias);
        assert_eq!(cnt[3], 5);
    }

    #[test]
    fn near_mvs_are_clamped_to_a_macroblock_past_the_frame() {
        let b = Bounds { left: -128, right: 256, top: -128, bottom: 128 };
        assert_eq!(clamp_mv(Mv { x: -500, y: 500 }, &b), Mv { x: -128, y: 128 });
        assert_eq!(clamp_mv(Mv { x: 10, y: -10 }, &b), Mv { x: 10, y: -10 });
    }

    #[test]
    fn the_grid_has_a_border_of_defaults() {
        let g = MbGrid::new(3, 2);
        assert_eq!(g.index(-1, -1), 0);
        assert_eq!(g.index(0, 0), 5);
        assert_eq!(g.index(1, 2), 11);
        assert_eq!(g.get(1, 2).y_mode, DC_PRED);
    }

    #[test]
    fn a_zero_bool_stream_reads_dc_modes_on_a_key_frame() {
        // All zeros: B_PRED is the key frame luma tree's first leaf, and each subblock reads B_DC_PRED
        let seg = Segmentation::default();
        let probs = Probs::default();
        let fp = FrameProbs::default();
        let ctx = ModeContext { key_frame: true, segmentation: &seg, probs: &probs, frame_probs: &fp, sign_bias: [false; 4] };
        let mut grid = MbGrid::new(2, 1);
        let mut d = BoolDecoder::new(&[]);
        read_row(&mut d, &ctx, &mut grid, 0);
        let mb = grid.get(0, 1);
        assert_eq!((mb.y_mode, mb.uv_mode, mb.b_modes, mb.ref_frame), (B_PRED, DC_PRED, [B_DC_PRED; 16], INTRA_FRAME));
    }
}
