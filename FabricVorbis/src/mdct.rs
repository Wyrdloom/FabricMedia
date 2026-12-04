//! The inverse MDCT Vorbis uses (no scaling): `y[n] = Σ X[k] cos(π/M (n + ½ + M/2)(k + ½))` for `M` coefficients and
//! `2M` samples, computed through a DCT-IV of size `M`, itself through a complex FFT of size `M/2`.

/// A complex number.
#[derive(Clone, Copy, Debug)]
struct C(f64, f64);

impl C {
    fn mul(self, o: C) -> C {
        C(self.0 * o.0 - self.1 * o.1, self.0 * o.1 + self.1 * o.0)
    }
    fn cis(angle: f64) -> C {
        C(angle.cos(), angle.sin())
    }
}

/// An in-place radix-2 FFT (`exp(-2πi jk/n)`), `n` a power of two.
fn fft(a: &mut [C]) {
    let n = a.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            a.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let w = C::cis(-2.0 * std::f64::consts::PI / len as f64);
        for start in (0..n).step_by(len) {
            let mut t = C(1.0, 0.0);
            for k in 0..len / 2 {
                let u = a[start + k];
                let v = a[start + k + len / 2].mul(t);
                a[start + k] = C(u.0 + v.0, u.1 + v.1);
                a[start + k + len / 2] = C(u.0 - v.0, u.1 - v.1);
                t = t.mul(w);
            }
        }
        len <<= 1;
    }
}

/// DCT-IV: `u[m] = Σ x[k] cos(π/M (m + ½)(k + ½))`, `M` a power of two of at least 2.
fn dct4(x: &[f32]) -> Vec<f64> {
    let m = x.len();
    let half = m / 2;
    let pi = std::f64::consts::PI;
    let mut v: Vec<C> = (0..half)
        .map(|j| C(f64::from(x[2 * j]), f64::from(x[m - 1 - 2 * j])).mul(C::cis(-pi * (4 * j + 1) as f64 / (4 * m) as f64)))
        .collect();
    fft(&mut v);
    let mut u = vec![0.0f64; m];
    for (p, value) in v.iter().enumerate() {
        let w = value.mul(C::cis(-pi * p as f64 / m as f64));
        u[2 * p] = w.0;
        u[m - 1 - 2 * p] = -w.1;
    }
    u
}

/// The inverse MDCT of `spectrum` (`M` coefficients) into `out` (`2M` samples).
pub fn inverse(spectrum: &[f32], out: &mut [f32]) {
    let m = spectrum.len();
    let u = dct4(spectrum);
    for (n, slot) in out.iter_mut().enumerate().take(2 * m) {
        let at = n + m / 2;
        *slot = if at < m {
            u[at]
        } else if at < 2 * m {
            -u[2 * m - 1 - at]
        } else {
            -u[at - 2 * m]
        } as f32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slow(spectrum: &[f32]) -> Vec<f64> {
        let m = spectrum.len();
        (0..2 * m)
            .map(|n| {
                spectrum.iter().enumerate().map(|(k, x)| f64::from(*x) * (std::f64::consts::PI / m as f64 * (n as f64 + 0.5 + m as f64 / 2.0) * (k as f64 + 0.5)).cos()).sum()
            })
            .collect()
    }

    #[test]
    fn the_fast_transform_is_the_formula() {
        for m in [32usize, 128, 1024] {
            let spectrum: Vec<f32> = (0..m).map(|k| ((k * 7919) % 101) as f32 / 50.0 - 1.0).collect();
            let mut fast = vec![0.0f32; 2 * m];
            inverse(&spectrum, &mut fast);
            let want = slow(&spectrum);
            for (n, (a, b)) in fast.iter().zip(&want).enumerate() {
                assert!((f64::from(*a) - b).abs() < 1e-3, "M {m}, sample {n}: {a} against {b}");
            }
        }
    }
}
