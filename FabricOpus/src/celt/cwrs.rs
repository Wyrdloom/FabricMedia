//! Pulse vectors from their index (`cwrs.c`, RFC 6716 section 4.3.4.2): the `i`th of the V(N,K) ways to put K unit
//! pulses, with signs, in N places, read with the range decoder.

use crate::range::RangeDecoder;

/// Moves `u` (row `n` of U(n, k) for k in 0..len) to the next row: u[i][j] = u[i-1][j] + u[i][j-1] + u[i-1][j-1].
fn unext(u: &mut [u32], ui0: u32) {
    let mut ui0 = ui0;
    let len = u.len();
    let mut j = 1;
    while j < len {
        let ui1 = u[j].wrapping_add(u[j - 1]).wrapping_add(ui0);
        u[j - 1] = ui0;
        ui0 = ui1;
        j += 1;
    }
    if let Some(last) = u.get_mut(j - 1) {
        *last = ui0;
    }
}

/// Moves `u` back a row: u[i-1][j] = u[i][j] - u[i][j-1] - u[i-1][j-1].
fn uprev(u: &mut [u32], ui0: u32) {
    let mut ui0 = ui0;
    let len = u.len();
    let mut j = 1;
    while j < len {
        let ui1 = u[j].wrapping_sub(u[j - 1]).wrapping_sub(ui0);
        u[j - 1] = ui0;
        ui0 = ui1;
        j += 1;
    }
    if let Some(last) = u.get_mut(j - 1) {
        *last = ui0;
    }
}

/// V(n, k), with `u` left holding U(n, 0..=k+1). Needs n >= 2 and k >= 1.
fn ncwrs_urow(n: usize, k: usize, u: &mut [u32]) -> u32 {
    let len = k + 2;
    u[0] = 0;
    u[1] = 1;
    for (kk, slot) in u.iter_mut().enumerate().take(len).skip(2) {
        *slot = ((kk as u32) << 1).wrapping_sub(1);
    }
    for _ in 2..n {
        unext(&mut u[1..k + 2], 1);
    }
    u[k].wrapping_add(u[k + 1])
}

/// Fills `y` with the pulse vector of index `i` (`u` as `ncwrs_urow` left it).
fn cwrsi(n: usize, mut k: usize, mut i: u32, y: &mut [i32], u: &mut [u32]) {
    for yj_slot in y.iter_mut().take(n) {
        let p = u[k + 1];
        let s: i32 = if i >= p { -1 } else { 0 };
        if s != 0 {
            i -= p;
        }
        let yj = k as i32;
        let mut p = u[k];
        while p > i && k > 0 {
            k -= 1;
            p = u[k];
        }
        i = i.wrapping_sub(p);
        let yj = yj - k as i32;
        *yj_slot = (yj + s) ^ s;
        uprev(&mut u[..k + 2], 0);
    }
}

/// Reads a vector of `n` values whose magnitudes add up to `k` (both at least 1; `n` at least 2).
pub fn decode_pulses(y: &mut [i32], n: usize, k: usize, dec: &mut RangeDecoder) {
    if n < 2 || k == 0 || y.len() < n {
        for v in y.iter_mut() {
            *v = 0;
        }
        return;
    }
    let mut u = vec![0u32; k + 2];
    let total = ncwrs_urow(n, k, &mut u);
    let i = dec.uint(total);
    cwrsi(n, k, i, y, &mut u);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// V(N, K) by its definition: the number of N-vectors of integers whose magnitudes add up to K.
    fn v(n: usize, k: usize) -> u64 {
        if k == 0 {
            return 1;
        }
        if n == 0 {
            return 0;
        }
        // V(N,K) = V(N-1,K) + V(N,K-1) + V(N-1,K-1)
        v(n - 1, k) + v(n, k - 1) + v(n - 1, k - 1)
    }

    #[test]
    fn counts_match_the_definition() {
        for n in 2..8 {
            for k in 1..6 {
                let mut u = vec![0u32; k + 2];
                assert_eq!(u64::from(ncwrs_urow(n, k, &mut u)), v(n, k), "V({n},{k})");
            }
        }
    }

    #[test]
    fn every_index_gives_a_different_vector_of_k_pulses() {
        for (n, k) in [(2, 1), (2, 3), (3, 2), (4, 3), (5, 2)] {
            let mut seen = std::collections::HashSet::new();
            let mut u = vec![0u32; k + 2];
            let total = ncwrs_urow(n, k, &mut u);
            for i in 0..total {
                let mut u = vec![0u32; k + 2];
                ncwrs_urow(n, k, &mut u);
                let mut y = vec![0; n];
                cwrsi(n, k, i, &mut y, &mut u);
                assert_eq!(y.iter().map(|x| x.unsigned_abs() as usize).sum::<usize>(), k, "{y:?}");
                assert!(seen.insert(y.clone()), "{y:?} twice");
            }
        }
    }

    #[test]
    fn the_first_index_is_all_pulses_on_the_first_place() {
        let mut u = vec![0u32; 5];
        ncwrs_urow(4, 3, &mut u);
        let mut y = [0; 4];
        cwrsi(4, 3, 0, &mut y, &mut u);
        assert_eq!(y, [3, 0, 0, 0]);
    }
}
