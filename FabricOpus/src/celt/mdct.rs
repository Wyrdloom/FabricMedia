//! CELT's inverse MDCT (`mdct.c`, `kiss_fft.c`): an N/4-point complex inverse FFT (mixed radix 2, 3, 4 and 5, over
//! the mode's twiddles) between a pre- and a post-rotation, then the window's overlap-add halves. The four sizes are
//! the mode's 1920 shifted down by 0 to 3, for 20, 10, 5 and 2.5 ms blocks.

use super::tables::{FFT_BITREV60, FFT_BITREV120, FFT_BITREV240, FFT_BITREV480, FFT_TWIDDLES};
use std::sync::OnceLock;

/// The pre- and post-rotations' cos and sin of 2 pi (i + 1/8) / N, for each of the four sizes. (The reference turns
/// cos(2 pi i / N) through the extra eighth with a small-angle approximation; libopus since 1.1 uses these exact
/// values, and so does this, which keeps its output within float rounding of libopus's.)
fn rotations() -> &'static [Vec<(f32, f32)>; 4] {
    static TABLES: OnceLock<[Vec<(f32, f32)>; 4]> = OnceLock::new();
    TABLES.get_or_init(|| {
        std::array::from_fn(|shift| {
            let n = 1920 >> shift;
            (0..n / 4)
                .map(|i| {
                    let th = 2.0 * std::f64::consts::PI * (i as f64 + 0.125) / n as f64;
                    (th.cos() as f32, th.sin() as f32)
                })
                .collect()
        })
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Cpx {
    r: f32,
    i: f32,
}

fn tw(k: usize) -> Cpx {
    let t = FFT_TWIDDLES.get(k).copied().unwrap_or([1.0, 0.0]);
    Cpx { r: t[0], i: t[1] }
}

/// conj(b) * a, the inverse transform's twiddle.
fn mulc(a: Cpx, b: Cpx) -> Cpx {
    Cpx { r: a.r * b.r + a.i * b.i, i: a.i * b.r - a.r * b.i }
}

struct FftState {
    nfft: usize,
    shift: usize,
    factors: &'static [usize],
    bitrev: &'static [u16],
}

const STATES: [FftState; 4] = [
    FftState { nfft: 480, shift: 0, factors: &[4, 120, 4, 30, 2, 15, 3, 5, 5, 1], bitrev: &FFT_BITREV480 },
    FftState { nfft: 240, shift: 1, factors: &[4, 60, 4, 15, 3, 5, 5, 1], bitrev: &FFT_BITREV240 },
    FftState { nfft: 120, shift: 2, factors: &[4, 30, 2, 15, 3, 5, 5, 1], bitrev: &FFT_BITREV120 },
    FftState { nfft: 60, shift: 3, factors: &[4, 15, 3, 5, 5, 1], bitrev: &FFT_BITREV60 },
];

fn bfly2(f: &mut [Cpx], fstride: usize, m: usize, n: usize, mm: usize) {
    for i in 0..n {
        let base = i * mm;
        for j in 0..m {
            let t = mulc(f[base + j + m], tw(j * fstride));
            f[base + j + m] = Cpx { r: f[base + j].r - t.r, i: f[base + j].i - t.i };
            f[base + j].r += t.r;
            f[base + j].i += t.i;
        }
    }
}

fn bfly4(f: &mut [Cpx], fstride: usize, m: usize, n: usize, mm: usize) {
    for i in 0..n {
        let base = i * mm;
        for j in 0..m {
            let k = base + j;
            let s0 = mulc(f[k + m], tw(j * fstride));
            let s1 = mulc(f[k + 2 * m], tw(j * fstride * 2));
            let s2 = mulc(f[k + 3 * m], tw(j * fstride * 3));
            let s5 = Cpx { r: f[k].r - s1.r, i: f[k].i - s1.i };
            f[k].r += s1.r;
            f[k].i += s1.i;
            let s3 = Cpx { r: s0.r + s2.r, i: s0.i + s2.i };
            let s4 = Cpx { r: s0.r - s2.r, i: s0.i - s2.i };
            f[k + 2 * m] = Cpx { r: f[k].r - s3.r, i: f[k].i - s3.i };
            f[k].r += s3.r;
            f[k].i += s3.i;
            f[k + m] = Cpx { r: s5.r - s4.i, i: s5.i + s4.r };
            f[k + 3 * m] = Cpx { r: s5.r + s4.i, i: s5.i - s4.r };
        }
    }
}

fn bfly3(f: &mut [Cpx], fstride: usize, m: usize, n: usize, mm: usize) {
    let epi3 = tw(fstride * m);
    for i in 0..n {
        let base = i * mm;
        for j in 0..m {
            let k = base + j;
            let s1 = mulc(f[k + m], tw(j * fstride));
            let s2 = mulc(f[k + 2 * m], tw(j * fstride * 2));
            let s3 = Cpx { r: s1.r + s2.r, i: s1.i + s2.i };
            let mut s0 = Cpx { r: s1.r - s2.r, i: s1.i - s2.i };
            f[k + m] = Cpx { r: f[k].r - 0.5 * s3.r, i: f[k].i - 0.5 * s3.i };
            s0.r *= -epi3.i;
            s0.i *= -epi3.i;
            f[k].r += s3.r;
            f[k].i += s3.i;
            f[k + 2 * m] = Cpx { r: f[k + m].r + s0.i, i: f[k + m].i - s0.r };
            f[k + m].r -= s0.i;
            f[k + m].i += s0.r;
        }
    }
}

fn bfly5(f: &mut [Cpx], fstride: usize, m: usize, n: usize, mm: usize) {
    let ya = tw(fstride * m);
    let yb = tw(fstride * 2 * m);
    for i in 0..n {
        let base = i * mm;
        for u in 0..m {
            let (k0, k1, k2, k3, k4) = (base + u, base + u + m, base + u + 2 * m, base + u + 3 * m, base + u + 4 * m);
            let s0 = f[k0];
            let s1 = mulc(f[k1], tw(u * fstride));
            let s2 = mulc(f[k2], tw(2 * u * fstride));
            let s3 = mulc(f[k3], tw(3 * u * fstride));
            let s4 = mulc(f[k4], tw(4 * u * fstride));
            let s7 = Cpx { r: s1.r + s4.r, i: s1.i + s4.i };
            let s10 = Cpx { r: s1.r - s4.r, i: s1.i - s4.i };
            let s8 = Cpx { r: s2.r + s3.r, i: s2.i + s3.i };
            let s9 = Cpx { r: s2.r - s3.r, i: s2.i - s3.i };
            f[k0].r += s7.r + s8.r;
            f[k0].i += s7.i + s8.i;
            let s5 = Cpx { r: s0.r + s7.r * ya.r + s8.r * yb.r, i: s0.i + s7.i * ya.r + s8.i * yb.r };
            let s6 = Cpx { r: -(s10.i * ya.i) - s9.i * yb.i, i: s10.r * ya.i + s9.r * yb.i };
            f[k1] = Cpx { r: s5.r - s6.r, i: s5.i - s6.i };
            f[k4] = Cpx { r: s5.r + s6.r, i: s5.i + s6.i };
            let s11 = Cpx { r: s0.r + s7.r * yb.r + s8.r * ya.r, i: s0.i + s7.i * yb.r + s8.i * ya.r };
            let s12 = Cpx { r: s10.i * yb.i - s9.i * ya.i, i: -(s10.r * yb.i) + s9.r * ya.i };
            f[k2] = Cpx { r: s11.r + s12.r, i: s11.i + s12.i };
            f[k3] = Cpx { r: s11.r - s12.r, i: s11.i - s12.i };
        }
    }
}

/// The unscaled inverse FFT of `fin` into `fout`.
fn ifft(st: &FftState, fin: &[Cpx], fout: &mut [Cpx]) {
    for (i, &v) in fin.iter().enumerate().take(st.nfft) {
        if let Some(slot) = fout.get_mut(usize::from(st.bitrev[i])) {
            *slot = v;
        }
    }
    let mut fstride = [1usize; 8];
    let mut l = 0;
    loop {
        let p = st.factors[2 * l];
        let m = st.factors[2 * l + 1];
        fstride[l + 1] = fstride[l] * p;
        l += 1;
        if m == 1 {
            break;
        }
    }
    let mut m = st.factors[2 * l - 1];
    for i in (0..l).rev() {
        let m2 = if i != 0 { st.factors[2 * i - 1] } else { 1 };
        let fs = fstride[i] << st.shift;
        match st.factors[2 * i] {
            2 => bfly2(fout, fs, m, fstride[i], m2),
            4 => bfly4(fout, fs, m, fstride[i], m2),
            3 => bfly3(fout, fs, m, fstride[i], m2),
            _ => bfly5(fout, fs, m, fstride[i], m2),
        }
        m = m2;
    }
}

/// The inverse MDCT of the `n2` coefficients `input[0], input[stride], ...` (one block of a frame whose blocks are
/// interleaved), overlap-added into `out` with the `overlap`-sample window: `out` must hold `n2 + overlap` samples,
/// the first `overlap` of them the previous block's tail.
pub fn backward(input: &[f32], out: &mut [f32], window: &[f32], overlap: usize, shift: usize, stride: usize) {
    let st = &STATES[shift.min(3)];
    let n = 1920 >> shift;
    let n2 = n >> 1;
    let n4 = n >> 2;
    let at = |i: usize| input.get(i).copied().unwrap_or(0.0);

    let rotations = &rotations()[shift.min(3)];
    let rot = |i: usize| rotations.get(i).copied().unwrap_or((1.0, 0.0));
    // Pre-rotate
    let mut f2 = vec![Cpx::default(); n4];
    for (i, slot) in f2.iter_mut().enumerate() {
        let xp1 = at(2 * stride * i);
        let xp2 = at(stride * (n2 - 1) - 2 * stride * i);
        let (c, s) = rot(i);
        *slot = Cpx { r: -(xp2 * c) + xp1 * s, i: -(xp2 * s) - xp1 * c };
    }
    let mut f = vec![Cpx::default(); n4];
    ifft(st, &f2, &mut f);
    // Post-rotate
    for (i, v) in f.iter_mut().enumerate() {
        let (re, im) = (v.r, v.i);
        let (c, s) = rot(i);
        *v = Cpx { r: re * c - im * s, i: im * c + re * s };
    }
    // De-shuffle the middle of the window: the flat buffer f[0..n2] read from both ends
    let flat: Vec<f32> = f.iter().flat_map(|c| [c.r, c.i]).collect();
    let mut y = vec![0.0f32; n2];
    for i in 0..n4 {
        y[2 * i] = -flat[2 * i];
        y[2 * i + 1] = flat[n2 - 1 - 2 * i];
    }
    // Mirror on both sides for TDAC. Positions are relative to out - (n2 - overlap) / 2.
    let base = (n2 - overlap) >> 1;
    let pos = |p: usize| p.wrapping_sub(base);
    let half = overlap / 2;
    // first half: fp1 from y[n4 - 1] down, written to xp1 from n2 - 1 down; the window's part overlap-added at yp1
    let mut fp1 = n4 as isize - 1;
    let mut xp1 = n2 - 1;
    let mut yp1 = n4 - half;
    let mut wp1 = 0usize;
    let mut wp2 = overlap.wrapping_sub(1);
    for i in 0..n4 {
        let x1 = y[fp1 as usize];
        if i < n4 - half {
            if let Some(o) = out.get_mut(pos(xp1)) {
                *o = x1;
            }
        } else {
            if let Some(o) = out.get_mut(pos(yp1)) {
                *o += -(window[wp1] * x1);
            }
            if let Some(o) = out.get_mut(pos(xp1)) {
                *o += window[wp2] * x1;
            }
            yp1 += 1;
            wp1 += 1;
            wp2 = wp2.wrapping_sub(1);
        }
        fp1 -= 1;
        xp1 = xp1.wrapping_sub(1);
    }
    // second half
    let mut yp2 = (n - 1).wrapping_sub(n4 - half);
    let mut wp1 = 0usize;
    let mut wp2 = overlap.wrapping_sub(1);
    for (i, (fp2, xp2)) in (n4..n2).zip(n2..).enumerate() {
        let x2 = y[fp2];
        if i < n4 - half {
            if let Some(o) = out.get_mut(pos(xp2)) {
                *o = x2;
            }
        } else {
            if let Some(o) = out.get_mut(pos(yp2)) {
                *o = window[wp1] * x2;
            }
            if let Some(o) = out.get_mut(pos(xp2)) {
                *o = window[wp2] * x2;
            }
            yp2 = yp2.wrapping_sub(1);
            wp1 += 1;
            wp2 = wp2.wrapping_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ifft_matches_a_direct_transform() {
        for st in &STATES {
            let n = st.nfft;
            let input: Vec<Cpx> = (0..n).map(|k| Cpx { r: ((k * 7) % 13) as f32 - 6.0, i: ((k * 5) % 11) as f32 - 5.0 }).collect();
            let mut out = vec![Cpx::default(); n];
            ifft(st, &input, &mut out);
            for t in [0, 1, n / 3, n - 1] {
                let (mut r, mut i) = (0.0f64, 0.0f64);
                for (k, v) in input.iter().enumerate() {
                    let a = 2.0 * std::f64::consts::PI * (k * t) as f64 / n as f64;
                    r += f64::from(v.r) * a.cos() - f64::from(v.i) * a.sin();
                    i += f64::from(v.r) * a.sin() + f64::from(v.i) * a.cos();
                }
                assert!((f64::from(out[t].r) - r).abs() < 1e-2 && (f64::from(out[t].i) - i).abs() < 1e-2, "n {n} t {t}");
            }
        }
    }

    #[test]
    fn one_coefficient_gives_one_cosine_in_the_middle() {
        // Away from the window's overlap, the output of a single coefficient k is A cos(pi / N2 (t + phi)(k + 1/2)),
        // the MDCT's basis function, with the same amplitude and phase for every k
        let shift = 2;
        let n2 = 1920 >> shift >> 1;
        let overlap = 120;
        let window = super::super::tables::WINDOW;
        let output = |k: usize| -> Vec<f32> {
            let input: Vec<f32> = (0..n2).map(|i| if i == k { 1.0 } else { 0.0 }).collect();
            let mut out = vec![0.0f32; n2 + overlap];
            backward(&input, &mut out, &window, overlap, shift, 1);
            out
        };
        // (amplitude by least squares, and what's left over)
        let fit = |out: &[f32], k: usize, phi: f64| -> (f64, f64) {
            let basis = |t: usize| (std::f64::consts::PI / n2 as f64 * (t as f64 + phi) * (k as f64 + 0.5)).cos();
            let (num, den) = (overlap..n2).fold((0.0, 0.0), |(a, b), t| (a + f64::from(out[t]) * basis(t), b + basis(t) * basis(t)));
            let amp = num / den;
            (amp, (overlap..n2).map(|t| (f64::from(out[t]) - amp * basis(t)).powi(2)).sum::<f64>())
        };
        // the phase, from k = 3 by trying every half sample
        let out3 = output(3);
        let phi = (-(4 * n2 as i64)..(4 * n2 as i64))
            .map(|h| h as f64 / 2.0)
            .min_by(|&a, &b| fit(&out3, 3, a).1.total_cmp(&fit(&out3, 3, b).1))
            .unwrap();
        let (amp3, err3) = fit(&out3, 3, phi);
        let (amp40, err40) = fit(&output(40), 40, phi);
        assert!(err3 < 1e-8 && err40 < 1e-8, "{err3} {err40}");
        assert!(amp3.abs() > 0.1 && (amp3 - amp40).abs() < 1e-4, "{amp3} {amp40}");
    }
}
