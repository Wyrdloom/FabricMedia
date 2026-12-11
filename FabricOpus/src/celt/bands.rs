//! Band shapes (`bands.c`, RFC 6716 section 4.3.4): each band's normalized spectrum, split in halves (time or
//! frequency, and mid and side for stereo) by coded angles until a half fits the pulse cache, its pulses read, or,
//! when no bits are left for it, folded from lower bands or filled with noise. Then the bands are scaled back to their
//! energies, and anti-collapse fills short blocks that got nothing.

use super::rate::{QTHETA_OFFSET, QTHETA_OFFSET_TWOPHASE, bits2pulses, cache, get_pulses, pulses2bits};
use super::tables::{EBANDS, LOG_N};
use super::vq::{SPREAD_AGGRESSIVE, alg_unquant, renormalise_vector};
use super::{NB_EBANDS, exp2};
use crate::range::{BITRES, RangeDecoder, ilog};

fn eb(i: usize) -> usize {
    EBANDS.get(i).copied().unwrap_or(0).max(0) as usize
}

pub fn lcg_rand(seed: u32) -> u32 {
    seed.wrapping_mul(1664525).wrapping_add(1013904223)
}

fn frac_mul16(a: i32, b: i32) -> i32 {
    (16384 + (a as i16 as i32) * (b as i16 as i32)) >> 15
}

/// A cosine that is the same on every platform, since the allocation depends on it.
fn bitexact_cos(x: i32) -> i32 {
    let tmp = (4096 + x * x) >> 13;
    let x2 = tmp;
    let x2 = (32767 - x2) + frac_mul16(x2, -7651 + frac_mul16(x2, 8277 + frac_mul16(-626, x2)));
    1 + x2
}

fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    let lc = ilog(icos as u32);
    let ls = ilog(isin as u32);
    let icos = icos << (15 - lc).max(0);
    let isin = isin << (15 - ls).max(0);
    (ls - lc) * (1 << 11) + frac_mul16(isin, frac_mul16(isin, -2597) + 7932) - frac_mul16(icos, frac_mul16(icos, -2597) + 7932)
}

/// sqrt rounded down, as the triangular angle distribution needs it.
fn isqrt32(val: u32) -> u32 {
    if val == 0 {
        return 0;
    }
    let mut val = val;
    let mut g = 0u32;
    let mut bshift = (ilog(val) - 1) >> 1;
    let mut b = 1u32 << bshift;
    loop {
        let t = ((g << 1) + b) << bshift;
        if t <= val {
            g += b;
            val -= t;
        }
        b >>= 1;
        bshift -= 1;
        if bshift < 0 {
            break;
        }
    }
    g
}

/// Scales each band of `x` (unit energy) by its amplitude, into `freq`, up to band `end`; the rest is zero.
pub fn denormalise_bands(x: &[f32], freq: &mut [f32], band_e: &[f32], end: usize, m: usize, n: usize) {
    for (i, &g) in band_e.iter().enumerate().take(end) {
        for j in m * eb(i)..m * eb(i + 1) {
            if let (Some(f), Some(&v)) = (freq.get_mut(j), x.get(j)) {
                *f = v * g;
            }
        }
    }
    for f in freq.iter_mut().take(n).skip(m * eb(end)) {
        *f = 0.0;
    }
}

/// Fills short blocks that got no pulses with noise at about the energy they had lately (RFC 6716 4.3.5).
#[allow(clippy::too_many_arguments)]
pub fn anti_collapse(x_all: &mut [f32], collapse_masks: &[u8], lm: usize, c: usize, size: usize, start: usize, end: usize, log_e: &[f32],
    prev1: &[f32], prev2: &[f32], pulses: &[i32], mut seed: u32) {
    for i in start..end {
        let n0 = eb(i + 1) - eb(i);
        if n0 == 0 {
            continue;
        }
        let depth = (1 + pulses[i]) / ((n0 as i32) << lm);
        let thresh = 0.5 * exp2(-0.125 * depth as f32);
        let sqrt_1 = 1.0 / ((n0 << lm) as f32).sqrt();
        for ch in 0..c {
            let mut p1 = prev1[ch * NB_EBANDS + i];
            let mut p2 = prev2[ch * NB_EBANDS + i];
            if c == 1 {
                p1 = p1.max(prev1[NB_EBANDS + i]);
                p2 = p2.max(prev2[NB_EBANDS + i]);
            }
            let ediff = (log_e[ch * NB_EBANDS + i] - p1.min(p2)).max(0.0);
            let mut r = 2.0 * exp2(-ediff);
            if lm == 3 {
                r *= std::f32::consts::SQRT_2;
            }
            r = thresh.min(r);
            r *= sqrt_1;
            let base = ch * size + (eb(i) << lm);
            let Some(x) = x_all.get_mut(base..base + (n0 << lm)) else { continue };
            let mut renormalize = false;
            for k in 0..1usize << lm {
                if collapse_masks[i * c + ch] & (1 << k) == 0 {
                    for j in 0..n0 {
                        seed = lcg_rand(seed);
                        x[(j << lm) + k] = if seed & 0x8000 != 0 { r } else { -r };
                    }
                    renormalize = true;
                }
            }
            if renormalize {
                renormalise_vector(x, 1.0);
            }
        }
    }
}

fn stereo_merge(x: &mut [f32], y: &mut [f32], mid: f32, n: usize) {
    let mut xp = 0.0f32;
    let mut side = 0.0f32;
    for j in 0..n {
        xp += x[j] * y[j];
        side += y[j] * y[j];
    }
    xp *= mid;
    let mid2 = mid;
    let el = mid2 * mid2 + side - 2.0 * xp;
    let er = mid2 * mid2 + side + 2.0 * xp;
    if er < 6e-4 || el < 6e-4 {
        y[..n].copy_from_slice(&x[..n]);
        return;
    }
    let lgain = 1.0 / el.sqrt();
    let rgain = 1.0 / er.sqrt();
    for j in 0..n {
        let l = mid * x[j];
        let r = y[j];
        x[j] = lgain * (l - r);
        y[j] = rgain * (l + r);
    }
}

const ORDERY_TABLE: [usize; 30] = [1, 0, 3, 0, 2, 1, 7, 0, 4, 3, 6, 1, 5, 2, 15, 0, 8, 7, 12, 3, 11, 4, 14, 1, 9, 6, 13, 2, 10, 5];

fn deinterleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = vec![0.0f32; n];
    for i in 0..stride {
        let row = if hadamard { ORDERY_TABLE.get(stride + i - 2).copied().unwrap_or(i).min(stride - 1) } else { i };
        for j in 0..n0 {
            tmp[row * n0 + j] = x[j * stride + i];
        }
    }
    x[..n].copy_from_slice(&tmp);
}

fn interleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = vec![0.0f32; n];
    for i in 0..stride {
        let row = if hadamard { ORDERY_TABLE.get(stride + i - 2).copied().unwrap_or(i).min(stride - 1) } else { i };
        for j in 0..n0 {
            tmp[j * stride + i] = x[row * n0 + j];
        }
    }
    x[..n].copy_from_slice(&tmp);
}

pub fn haar1(x: &mut [f32], n0: usize, stride: usize) {
    let n0 = n0 >> 1;
    for i in 0..stride {
        for j in 0..n0 {
            let a = stride * 2 * j + i;
            let b = stride * (2 * j + 1) + i;
            if b >= x.len() {
                return;
            }
            let tmp1 = std::f32::consts::FRAC_1_SQRT_2 * x[a];
            let tmp2 = std::f32::consts::FRAC_1_SQRT_2 * x[b];
            x[a] = tmp1 + tmp2;
            x[b] = tmp1 - tmp2;
        }
    }
}

fn compute_qn(n: i32, b: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    const EXP2_TABLE8: [i32; 8] = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
    let mut n2 = 2 * n - 1;
    if stereo && n == 2 {
        n2 -= 1;
    }
    let mut qb = (b - pulse_cap - (4 << BITRES)).min((b + n2 * offset) / n2.max(1));
    qb = qb.min(8 << BITRES);
    if qb < (1 << BITRES >> 1) {
        1
    } else {
        let qn = EXP2_TABLE8[(qb & 7) as usize] >> (14 - (qb >> BITRES)).clamp(0, 31);
        ((qn + 1) >> 1) << 1
    }
}

/// What a band's decoding shares across its halves.
struct Ctx<'a, 'b> {
    dec: &'a mut RangeDecoder<'b>,
    remaining_bits: i32,
    seed: u32,
    spread: i32,
    intensity: usize,
    band: usize,
    tf_change: i32,
    /// Set for a mono decoder: a stereo frame's side is never inverted, since the downmix would cancel it.
    disable_inv: bool,
}

/// Decodes one band (or half of one): `x`, and `y` for a stereo pair. Returns its collapse mask.
#[allow(clippy::too_many_arguments)]
fn quant_band(ctx: &mut Ctx, x: &mut [f32], y: Option<&mut [f32]>, n: usize, mut b: i32, big_b: usize, lowband: Option<&[f32]>,
    lm: i32, lowband_out: Option<&mut [f32]>, level: i32, gain: f32, mut fill: u32) -> u32 {
    let n0 = n;
    let mut n_b = n;
    let mut big_b = big_b.max(1);
    let b0_orig = big_b;
    let long_blocks = b0_orig == 1;
    n_b /= big_b;
    let mut time_divide = 0;
    let mut recombine = 0;
    let mut tf_change = ctx.tf_change;
    let stereo = y.is_some();
    let mut cm: u32 = 0;
    let mut n = n;
    let mut lm = lm;

    if n == 1 {
        let set = |v: &mut f32, ctx: &mut Ctx, b: &mut i32| {
            let mut sign = 0;
            if ctx.remaining_bits >= 1 << BITRES {
                sign = ctx.dec.bits(1);
                ctx.remaining_bits -= 1 << BITRES;
                *b -= 1 << BITRES;
            }
            *v = if sign != 0 { -1.0 } else { 1.0 };
        };
        set(&mut x[0], ctx, &mut b);
        if let Some(y) = y {
            set(&mut y[0], ctx, &mut b);
        }
        if let Some(out) = lowband_out {
            out[0] = x[0];
        }
        return 1;
    }

    // A copy of the folding source, which recombining and reordering change
    let mut lowband_buf: Option<Vec<f32>> = lowband.map(|l| l[..n.min(l.len())].to_vec());
    if let Some(l) = lowband_buf.as_mut() {
        l.resize(n, 0.0);
    }

    if !stereo && level == 0 {
        if tf_change > 0 {
            recombine = tf_change;
        }
        for k in 0..recombine {
            const BIT_INTERLEAVE_TABLE: [u32; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
            if let Some(l) = lowband_buf.as_mut() {
                haar1(l, n >> k, 1 << k);
            }
            fill = BIT_INTERLEAVE_TABLE[(fill & 0xF) as usize] | (BIT_INTERLEAVE_TABLE[((fill >> 4) & 0xF) as usize] << 2);
        }
        big_b >>= recombine;
        n_b <<= recombine;
        while n_b & 1 == 0 && tf_change < 0 {
            if let Some(l) = lowband_buf.as_mut() {
                haar1(l, n_b, big_b);
            }
            fill |= fill << big_b;
            big_b <<= 1;
            n_b >>= 1;
            time_divide += 1;
            tf_change += 1;
        }
        if big_b > 1
            && let Some(l) = lowband_buf.as_mut()
        {
            deinterleave_hadamard(l, n_b >> recombine, big_b << recombine, long_blocks);
        }
    }
    let b0 = big_b;
    let mut lowband_out = lowband_out;

    let mut split = stereo;
    let cache = cache(ctx.band, lm);
    let cache_last = i32::from(cache.get(usize::from(cache.first().copied().unwrap_or(0))).copied().unwrap_or(0));
    if !stereo && lm != -1 && b > cache_last + 12 && n > 2 {
        n >>= 1;
        split = true;
        lm -= 1;
        if big_b == 1 {
            fill = (fill & 1) | (fill << 1);
        }
        big_b = (big_b + 1) >> 1;
    }

    let mut mid = 0.0f32;
    let mut inv = false;
    let mut y = y;
    if split {
        let pulse_cap = i32::from(LOG_N[ctx.band]) + lm * (1 << BITRES);
        let offset = (pulse_cap >> 1) - if stereo && n == 2 { QTHETA_OFFSET_TWOPHASE } else { QTHETA_OFFSET };
        let mut qn = compute_qn(n as i32, b, offset, pulse_cap, stereo);
        if stereo && ctx.band >= ctx.intensity {
            qn = 1;
        }
        let tell = ctx.dec.tell_frac();
        let mut itheta: i32 = 0;
        if qn != 1 {
            if stereo && n > 2 {
                let p0 = 3;
                let x0 = qn / 2;
                let ft = p0 * (x0 + 1) + x0;
                let fs = ctx.dec.decode(ft as u32) as i32;
                let xv = if fs < (x0 + 1) * p0 { fs / p0 } else { x0 + 1 + (fs - (x0 + 1) * p0) };
                let (fl, fh) = if xv <= x0 { (p0 * xv, p0 * (xv + 1)) } else { ((xv - 1 - x0) + (x0 + 1) * p0, (xv - x0) + (x0 + 1) * p0) };
                ctx.dec.update(fl as u32, fh as u32, ft as u32);
                itheta = xv;
            } else if b0 > 1 || stereo {
                itheta = ctx.dec.uint((qn + 1) as u32) as i32;
            } else {
                let ft = ((qn >> 1) + 1) * ((qn >> 1) + 1);
                let fm = ctx.dec.decode(ft as u32) as i32;
                let (fs, fl);
                if fm < (((qn >> 1) * ((qn >> 1) + 1)) >> 1) {
                    itheta = (isqrt32(8 * fm as u32 + 1) as i32 - 1) >> 1;
                    fs = itheta + 1;
                    fl = (itheta * (itheta + 1)) >> 1;
                } else {
                    itheta = (2 * (qn + 1) - isqrt32(8 * (ft - fm - 1) as u32 + 1) as i32) >> 1;
                    fs = qn + 1 - itheta;
                    fl = ft - (((qn + 1 - itheta) * (qn + 2 - itheta)) >> 1);
                }
                ctx.dec.update(fl as u32, (fl + fs) as u32, ft as u32);
            }
            itheta = itheta * 16384 / qn;
        } else if stereo {
            if b > 2 << BITRES && ctx.remaining_bits > 2 << BITRES {
                inv = ctx.dec.bit_logp(2) && !ctx.disable_inv;
            }
            itheta = 0;
        }
        let qalloc = ctx.dec.tell_frac() - tell;
        b -= qalloc;
        let orig_fill = fill;
        let (imid, iside, mut delta);
        if itheta == 0 {
            imid = 32767;
            iside = 0;
            fill &= (1 << big_b) - 1;
            delta = -16384;
        } else if itheta == 16384 {
            imid = 0;
            iside = 32767;
            fill &= ((1 << big_b) - 1) << big_b;
            delta = 16384;
        } else {
            imid = bitexact_cos(itheta);
            iside = bitexact_cos(16384 - itheta);
            delta = frac_mul16(((n as i32) - 1) << 7, bitexact_log2tan(iside, imid));
        }
        mid = (1.0f32 / 32768.0) * imid as f32;
        let side = (1.0f32 / 32768.0) * iside as f32;

        if n == 2 && stereo {
            let Some(yy) = y.as_deref_mut() else { return cm };
            let mut mbits = b;
            let mut sbits = 0;
            if itheta != 0 && itheta != 16384 {
                sbits = 1 << BITRES;
            }
            mbits -= sbits;
            let swap = itheta > 8192;
            ctx.remaining_bits -= qalloc + sbits;
            let mut sign = 0;
            if sbits != 0 {
                sign = ctx.dec.bits(1) as i32;
            }
            let sign = 1 - 2 * sign;
            let (x2, y2): (&mut [f32], &mut [f32]) = if swap { (yy, &mut *x) } else { (&mut *x, yy) };
            cm = quant_band(ctx, x2, None, n, mbits, big_b, lowband_buf.as_deref(), lm, lowband_out.take(), level, gain, orig_fill);
            y2[0] = -(sign as f32) * x2[1];
            y2[1] = sign as f32 * x2[0];
            let (xx, yy): (&mut [f32], &mut [f32]) = if swap { (y2, x2) } else { (x2, y2) };
            xx[0] *= mid;
            xx[1] *= mid;
            yy[0] *= side;
            yy[1] *= side;
            let tmp = xx[0];
            xx[0] = tmp - yy[0];
            yy[0] += tmp;
            let tmp = xx[1];
            xx[1] = tmp - yy[1];
            yy[1] += tmp;
        } else {
            if b0 > 1 && !stereo && (itheta & 0x3fff) != 0 {
                if itheta > 8192 {
                    delta -= delta >> (4 - lm).max(0);
                } else {
                    delta = 0.min(delta + (((n as i32) << BITRES) >> (5 - lm).max(0)));
                }
            }
            let mbits = 0.max(b.min((b - delta) / 2));
            let mut sbits = b - mbits;
            let mut mbits = mbits;
            ctx.remaining_bits -= qalloc;
            let next_level = if stereo { level } else { level + 1 };
            let side_gain = gain * side;
            let mid_gain = if stereo { 1.0 } else { gain * mid };
            let stereo_shift = if stereo { 0 } else { b0 >> 1 };
            // The halves: X and Y for stereo, the two halves of X for a split
            let (xh, yh): (&mut [f32], &mut [f32]) = match y.as_deref_mut() {
                Some(yy) => (&mut x[..n], &mut yy[..n]),
                None => {
                    let (a, bb) = x.split_at_mut(n);
                    let l = n.min(bb.len());
                    (a, &mut bb[..l])
                }
            };
            let next_lowband2: Option<Vec<f32>> = if !stereo { lowband_buf.as_ref().map(|l| l.get(n..).unwrap_or(&[]).to_vec()) } else { None };
            let rebalance0 = ctx.remaining_bits;
            if mbits >= sbits {
                let out1 = if stereo { lowband_out.as_deref_mut() } else { None };
                cm = quant_band(ctx, xh, None, n, mbits, big_b, lowband_buf.as_deref(), lm, out1, next_level, mid_gain, fill);
                let rebalance = mbits - (rebalance0 - ctx.remaining_bits);
                if rebalance > 3 << BITRES && itheta != 0 {
                    sbits += rebalance - (3 << BITRES);
                }
                cm |= quant_band(ctx, yh, None, n, sbits, big_b, next_lowband2.as_deref(), lm, None, next_level, side_gain, fill >> big_b)
                    << stereo_shift;
            } else {
                cm = quant_band(ctx, yh, None, n, sbits, big_b, next_lowband2.as_deref(), lm, None, next_level, side_gain, fill >> big_b)
                    << stereo_shift;
                let rebalance = sbits - (rebalance0 - ctx.remaining_bits);
                if rebalance > 3 << BITRES && itheta != 16384 {
                    mbits += rebalance - (3 << BITRES);
                }
                let out1 = if stereo { lowband_out.as_deref_mut() } else { None };
                cm |= quant_band(ctx, xh, None, n, mbits, big_b, lowband_buf.as_deref(), lm, out1, next_level, mid_gain, fill);
            }
            if !stereo {
                // (handled below at level 0)
                return finish_mono(x, n0, n_b, b0, recombine, time_divide, long_blocks, level, lowband_out, cm);
            }
        }
    } else {
        // The plain case: pulses, or folding, or noise
        let mut q = bits2pulses(ctx.band, lm, b);
        let mut curr_bits = pulses2bits(ctx.band, lm, q);
        ctx.remaining_bits -= curr_bits;
        while ctx.remaining_bits < 0 && q > 0 {
            ctx.remaining_bits += curr_bits;
            q -= 1;
            curr_bits = pulses2bits(ctx.band, lm, q);
            ctx.remaining_bits -= curr_bits;
        }
        if q != 0 {
            let k = get_pulses(q) as usize;
            cm = alg_unquant(&mut x[..n], n, k, ctx.spread, big_b, ctx.dec, gain);
        } else {
            let cm_mask = ((1u64 << big_b.min(63)) - 1) as u32;
            fill &= cm_mask;
            if fill == 0 {
                for v in x[..n].iter_mut() {
                    *v = 0.0;
                }
            } else {
                match lowband_buf.as_deref() {
                    None => {
                        for v in x[..n].iter_mut() {
                            ctx.seed = lcg_rand(ctx.seed);
                            *v = ((ctx.seed as i32) >> 20) as f32;
                        }
                        cm = cm_mask;
                    }
                    Some(l) => {
                        for (v, &lv) in x[..n].iter_mut().zip(l) {
                            ctx.seed = lcg_rand(ctx.seed);
                            let tmp = if ctx.seed & 0x8000 != 0 { 1.0f32 / 256.0 } else { -1.0f32 / 256.0 };
                            *v = lv + tmp;
                        }
                        cm = fill;
                    }
                }
                renormalise_vector(&mut x[..n], gain);
            }
        }
    }

    if stereo {
        if let Some(yy) = y {
            if n != 2 {
                stereo_merge(x, yy, mid, n);
            }
            if inv {
                for v in yy[..n].iter_mut() {
                    *v = -*v;
                }
            }
        }
        return cm;
    }
    finish_mono(x, n0, n_b, b0, recombine, time_divide, long_blocks, level, lowband_out, cm)
}

/// Undoes a mono band's reordering and time-frequency changes (at level 0) and keeps a copy for folding.
#[allow(clippy::too_many_arguments)]
fn finish_mono(x: &mut [f32], n0: usize, n_b: usize, b0: usize, recombine: i32, time_divide: i32, long_blocks: bool,
    level: i32, lowband_out: Option<&mut [f32]>, mut cm: u32) -> u32 {
    if level != 0 {
        return cm;
    }
    if b0 > 1 {
        interleave_hadamard(x, n_b >> recombine, b0 << recombine, long_blocks);
    }
    let mut n_b = n_b;
    let mut big_b = b0;
    for _ in 0..time_divide {
        big_b >>= 1;
        n_b <<= 1;
        cm |= cm >> big_b;
        haar1(x, n_b, big_b);
    }
    for k in 0..recombine {
        const BIT_DEINTERLEAVE_TABLE: [u32; 16] = [0x00, 0x03, 0x0C, 0x0F, 0x30, 0x33, 0x3C, 0x3F, 0xC0, 0xC3, 0xCC, 0xCF, 0xF0, 0xF3, 0xFC, 0xFF];
        cm = BIT_DEINTERLEAVE_TABLE[(cm & 0xF) as usize];
        haar1(x, n0 >> k, 1 << k);
    }
    big_b <<= recombine;
    if let Some(out) = lowband_out {
        // (sqrt(N0 << 22) in fixed point; the shift is nothing in float)
        let nn = (n0 as f32).sqrt();
        for (o, &v) in out.iter_mut().zip(&x[..n0]) {
            *o = nn * v;
        }
    }
    cm & ((1u64 << big_b.min(63)) - 1) as u32
}

/// Decodes every band's shape (into `x`, and `y` for stereo), returning their collapse masks.
#[allow(clippy::too_many_arguments)]
pub fn quant_all_bands(start: usize, end: usize, x_all: &mut [f32], y_all: Option<&mut [f32]>, collapse_masks: &mut [u8], pulses: &[i32],
    short_blocks: bool, spread: i32, mut dual_stereo: bool, intensity: usize, tf_res: &[i32], total_bits: i32, mut balance: i32,
    dec: &mut RangeDecoder, lm: usize, coded_bands: usize, seed: &mut u32, disable_inv: bool) {
    let m = 1usize << lm;
    let big_b = if short_blocks { m } else { 1 };
    let c = if y_all.is_some() { 2 } else { 1 };
    let norm_len = m * eb(NB_EBANDS);
    let mut norm = vec![0.0f32; norm_len];
    let mut norm2 = vec![0.0f32; norm_len];
    let mut y_all = y_all;
    let mut lowband_offset = 0usize;
    let mut update_lowband = true;
    let mut ctx = Ctx { dec, remaining_bits: 0, seed: *seed, spread, intensity, band: 0, tf_change: 0, disable_inv };
    for i in start..end {
        let n = m * eb(i + 1) - m * eb(i);
        let tell = ctx.dec.tell_frac();
        if i != start {
            balance -= tell;
        }
        ctx.remaining_bits = total_bits - tell - 1;
        let b = if i < coded_bands {
            let curr_balance = balance / 3.min(coded_bands as i32 - i as i32).max(1);
            0.max(16383.min((ctx.remaining_bits + 1).min(pulses[i] + curr_balance)))
        } else {
            0
        };
        // (RFC 8251 section 9: the band after the first can always fold from it)
        if (m * eb(i) >= n + m * eb(start) || i == start + 1) && (update_lowband || lowband_offset == 0) {
            lowband_offset = i;
        }
        if i == start + 1 {
            let n1 = m * (eb(start + 1) - eb(start));
            let n2 = m * (eb(start + 2) - eb(start + 1));
            let offset = m * eb(start);
            if n2 > n1 {
                let (src, len) = (offset + 2 * n1 - n2, n2 - n1);
                norm.copy_within(src..src + len, offset + n1);
                if c == 2 {
                    norm2.copy_within(src..src + len, offset + n1);
                }
            }
        }
        ctx.tf_change = tf_res[i];
        ctx.band = i;
        let mut effective_lowband: Option<usize> = None;
        let (mut x_cm, mut y_cm);
        if lowband_offset != 0 && (spread != SPREAD_AGGRESSIVE || big_b > 1 || ctx.tf_change < 0) {
            let el = (m * eb(start)).max((m * eb(lowband_offset)).saturating_sub(n));
            effective_lowband = Some(el);
            let mut fold_start = lowband_offset;
            loop {
                if fold_start == 0 {
                    break;
                }
                fold_start -= 1;
                if m * eb(fold_start) <= el {
                    break;
                }
            }
            let mut fold_end = lowband_offset - 1;
            loop {
                fold_end += 1;
                if !(fold_end < i && m * eb(fold_end) < el + n) {
                    break;
                }
            }
            x_cm = 0;
            y_cm = 0;
            for fold_i in fold_start..fold_end.max(fold_start + 1) {
                x_cm |= u32::from(collapse_masks[fold_i * c]);
                y_cm |= u32::from(collapse_masks[fold_i * c + c - 1]);
            }
        } else {
            x_cm = (1u32 << big_b) - 1;
            y_cm = x_cm;
        }
        if dual_stereo && i == intensity {
            dual_stereo = false;
            for j in m * eb(start)..m * eb(i) {
                norm[j] = 0.5 * (norm[j] + norm2[j]);
            }
        }
        let xs = m * eb(i);
        let lowband_of = |buf: &[f32]| effective_lowband.map(|el| buf.get(el..(el + n).min(buf.len())).unwrap_or(&[]).to_vec());
        let Some(x) = x_all.get_mut(xs..xs + n) else { break };
        if dual_stereo {
            let Some(y) = y_all.as_deref_mut().and_then(|y| y.get_mut(xs..xs + n)) else { break };
            let lb = lowband_of(&norm);
            x_cm = quant_band(&mut ctx, x, None, n, b / 2, big_b, lb.as_deref(), lm as i32, Some(&mut norm[xs..xs + n]), 0, 1.0, x_cm);
            let lb2 = lowband_of(&norm2);
            y_cm = quant_band(&mut ctx, y, None, n, b / 2, big_b, lb2.as_deref(), lm as i32, Some(&mut norm2[xs..xs + n]), 0, 1.0, y_cm);
        } else {
            let y = y_all.as_deref_mut().and_then(|y| y.get_mut(xs..xs + n));
            let lb = lowband_of(&norm);
            x_cm = quant_band(&mut ctx, x, y, n, b, big_b, lb.as_deref(), lm as i32, Some(&mut norm[xs..xs + n]), 0, 1.0, x_cm | y_cm);
            y_cm = x_cm;
        }
        collapse_masks[i * c] = x_cm as u8;
        collapse_masks[i * c + c - 1] = y_cm as u8;
        balance += pulses[i] + tell;
        update_lowband = b > (n as i32) << BITRES;
    }
    *seed = ctx.seed;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bit_exact_cosine_matches_known_points() {
        // (0 and 16384 are never asked for: those angles are handled apart)
        assert!(bitexact_cos(1) >= 32766);
        // cos(pi/4) * 32768 is about 23170
        assert!((bitexact_cos(8192) - 23170).abs() <= 2, "{}", bitexact_cos(8192));
        assert!(bitexact_cos(16383) < 10);
    }

    #[test]
    fn log2tan_is_zero_at_45_degrees_and_odd() {
        let c = bitexact_cos(8192);
        assert_eq!(bitexact_log2tan(c, c), 0);
        let a = bitexact_log2tan(bitexact_cos(4000), bitexact_cos(16384 - 4000));
        let b = bitexact_log2tan(bitexact_cos(16384 - 4000), bitexact_cos(4000));
        assert!((a + b).abs() <= 2);
    }

    #[test]
    fn integer_square_roots_round_down() {
        for v in [0u32, 1, 2, 3, 4, 15, 16, 17, 1 << 20, u32::MAX] {
            let r = isqrt32(v) as u64;
            assert!(r * r <= u64::from(v) && (r + 1) * (r + 1) > u64::from(v), "{v}");
        }
    }

    #[test]
    fn haar_twice_is_the_identity() {
        let orig: Vec<f32> = (0..16).map(|i| i as f32).collect();
        let mut x = orig.clone();
        haar1(&mut x, 16, 1);
        haar1(&mut x, 16, 1);
        assert!(x.iter().zip(&orig).all(|(a, b)| (a - b).abs() < 1e-4));
    }

    #[test]
    fn hadamard_interleaving_undoes_itself() {
        for (n0, stride, h) in [(4, 2, false), (4, 4, true), (2, 8, true), (1, 16, true)] {
            let orig: Vec<f32> = (0..n0 * stride).map(|i| i as f32).collect();
            let mut x = orig.clone();
            deinterleave_hadamard(&mut x, n0, stride, h);
            interleave_hadamard(&mut x, n0, stride, h);
            assert_eq!(x, orig);
        }
    }

    #[test]
    fn the_angle_resolution_grows_with_bits() {
        let few = compute_qn(8, 20, 10, 40, false);
        let many = compute_qn(8, 400, 10, 40, false);
        assert_eq!(few, 1);
        assert!(many > few && many % 2 == 0 && many <= 256);
    }

    #[test]
    fn every_band_decodes_from_noise_to_finite_unit_shapes() {
        let bytes: Vec<u8> = (0..200u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        for lm in 0..4 {
            let m = 1 << lm;
            let n = m * 100;
            let mut x = vec![0.0f32; n];
            let mut y = vec![0.0f32; n];
            let mut masks = [0u8; 2 * NB_EBANDS];
            let pulses = [60 << BITRES; NB_EBANDS];
            let tf = [0; NB_EBANDS];
            let mut dec = RangeDecoder::new(&bytes);
            let mut seed = 1;
            quant_all_bands(0, NB_EBANDS, &mut x, Some(&mut y), &mut masks, &pulses, lm > 0, 2, false, 10, &tf, (200 * 8) << BITRES, 0,
                &mut dec, lm, NB_EBANDS, &mut seed, false);
            assert!(x.iter().chain(&y).all(|v| v.is_finite()));
            let e: f32 = x[..m].iter().map(|v| v * v).sum();
            assert!((e - 1.0).abs() < 1e-3, "band 0 at lm {lm}: {e}");
        }
    }
}
