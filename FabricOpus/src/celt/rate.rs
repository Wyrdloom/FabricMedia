//! How CELT shares a frame's bits among its bands (`rate.c`, RFC 6716 section 4.3.3): the allocation the decoder
//! works out from the same numbers the encoder had, the bands it skips, intensity and dual stereo, and the split of
//! each band's bits between fine energy and the pulses of its shape.

use super::tables::{BAND_ALLOCATION, CACHE_BITS, CACHE_INDEX, EBANDS, LOG_N};
use super::NB_EBANDS;
use crate::range::{BITRES, RangeDecoder};

const ALLOC_STEPS: i32 = 6;
pub const MAX_FINE_BITS: i32 = 8;
const FINE_OFFSET: i32 = 21;
pub const QTHETA_OFFSET: i32 = 4;
pub const QTHETA_OFFSET_TWOPHASE: i32 = 16;
const LOG_MAX_PSEUDO: i32 = 6;

const LOG2_FRAC_TABLE: [u8; 24] = [0, 8, 13, 16, 19, 21, 23, 24, 26, 27, 28, 29, 30, 31, 32, 32, 33, 34, 34, 35, 36, 36, 37, 37];

fn eb(i: usize) -> i32 {
    i32::from(EBANDS.get(i).copied().unwrap_or(0))
}

/// The pulse cache of band `band` at `LM` (one more than the frame's, -1 for a split below the smallest): its entry
/// count first, then the bits (less one) for each number of pseudo-pulses.
pub fn cache(band: usize, lm: i32) -> &'static [u8] {
    let index = ((lm + 1).max(0) as usize) * NB_EBANDS + band;
    let start = CACHE_INDEX.get(index).copied().unwrap_or(-1);
    if start < 0 {
        return &[0];
    }
    CACHE_BITS.get(start as usize..).unwrap_or(&[0])
}

/// How many pulses a pseudo-pulse count stands for.
pub fn get_pulses(i: i32) -> i32 {
    if i < 8 { i } else { (8 + (i & 7)) << ((i >> 3) - 1) }
}

/// The most pseudo-pulses that fit in `bits` (eighths of a bit).
pub fn bits2pulses(band: usize, lm: i32, bits: i32) -> i32 {
    let cache = cache(band, lm);
    let at = |i: i32| i32::from(cache.get(i as usize).copied().unwrap_or(0));
    let mut lo = 0;
    let mut hi = at(0);
    let bits = bits - 1;
    for _ in 0..LOG_MAX_PSEUDO {
        let mid = (lo + hi + 1) >> 1;
        if at(mid) >= bits {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    if bits - (if lo == 0 { -1 } else { at(lo) }) <= at(hi) - bits { lo } else { hi }
}

/// The bits (eighths) `pulses` pseudo-pulses cost.
pub fn pulses2bits(band: usize, lm: i32, pulses: i32) -> i32 {
    if pulses == 0 {
        return 0;
    }
    i32::from(cache(band, lm).get(pulses as usize).copied().unwrap_or(0)) + 1
}

/// What `compute_allocation` decides.
pub struct Allocation {
    pub coded_bands: usize,
    pub intensity: usize,
    pub dual_stereo: bool,
    pub balance: i32,
    pub pulses: [i32; NB_EBANDS],
    pub fine_quant: [i32; NB_EBANDS],
    pub fine_priority: [i32; NB_EBANDS],
}

/// Works out the allocation for bands `start..end`, reading the skip, intensity and dual stereo decisions from `dec`.
#[allow(clippy::too_many_arguments)]
pub fn compute_allocation(start: usize, end: usize, offsets: &[i32; NB_EBANDS], cap: &[i32; NB_EBANDS], alloc_trim: i32, total: i32,
    c: i32, lm: i32, dec: &mut RangeDecoder) -> Allocation {
    let mut total = total.max(0);
    let mut skip_start = start;
    let skip_rsv = if total >= 1 << BITRES { 1 << BITRES } else { 0 };
    total -= skip_rsv;
    let mut intensity_rsv = 0;
    let mut dual_stereo_rsv = 0;
    if c == 2 {
        intensity_rsv = i32::from(LOG2_FRAC_TABLE[(end - start).min(23)]);
        if intensity_rsv > total {
            intensity_rsv = 0;
        } else {
            total -= intensity_rsv;
            dual_stereo_rsv = if total >= 1 << BITRES { 1 << BITRES } else { 0 };
            total -= dual_stereo_rsv;
        }
    }
    let mut bits1 = [0i32; NB_EBANDS];
    let mut bits2 = [0i32; NB_EBANDS];
    let mut thresh = [0i32; NB_EBANDS];
    let mut trim_offset = [0i32; NB_EBANDS];
    for j in start..end {
        let w = eb(j + 1) - eb(j);
        thresh[j] = (c << BITRES).max((((3 * w) << lm) << BITRES) >> 4);
        trim_offset[j] = (c * w * (alloc_trim - 5 - lm) * (end as i32 - j as i32 - 1) * (1 << (lm + BITRES as i32))) >> 6;
        if w << lm == 1 {
            trim_offset[j] -= c << BITRES;
        }
    }
    let alloc = |row: usize, j: usize| i32::from(BAND_ALLOCATION[row][j]);
    let mut lo = 1i32;
    let mut hi = BAND_ALLOCATION.len() as i32 - 1;
    loop {
        let mut done = false;
        let mut psum = 0;
        let mid = (lo + hi) >> 1;
        for j in (start..end).rev() {
            let n = eb(j + 1) - eb(j);
            let mut bitsj = (c * n * alloc(mid as usize, j)) << lm >> 2;
            if bitsj > 0 {
                bitsj = (bitsj + trim_offset[j]).max(0);
            }
            bitsj += offsets[j];
            if bitsj >= thresh[j] || done {
                done = true;
                psum += bitsj.min(cap[j]);
            } else if bitsj >= c << BITRES {
                psum += c << BITRES;
            }
        }
        if psum > total {
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
        if lo > hi {
            break;
        }
    }
    hi = lo;
    lo -= 1;
    for j in start..end {
        let n = eb(j + 1) - eb(j);
        let mut bits1j = (c * n * alloc(lo as usize, j)) << lm >> 2;
        let mut bits2j = if hi as usize >= BAND_ALLOCATION.len() { cap[j] } else { (c * n * alloc(hi as usize, j)) << lm >> 2 };
        if bits1j > 0 {
            bits1j = (bits1j + trim_offset[j]).max(0);
        }
        if bits2j > 0 {
            bits2j = (bits2j + trim_offset[j]).max(0);
        }
        if lo > 0 {
            bits1j += offsets[j];
        }
        bits2j += offsets[j];
        if offsets[j] > 0 {
            skip_start = j;
        }
        bits2j = (bits2j - bits1j).max(0);
        bits1[j] = bits1j;
        bits2[j] = bits2j;
    }
    interp_bits2pulses(start, end, skip_start, &bits1, &bits2, &thresh, cap, total, skip_rsv, intensity_rsv, dual_stereo_rsv, c, lm, dec)
}

#[allow(clippy::too_many_arguments)]
fn interp_bits2pulses(start: usize, end: usize, skip_start: usize, bits1: &[i32; NB_EBANDS], bits2: &[i32; NB_EBANDS],
    thresh: &[i32; NB_EBANDS], cap: &[i32; NB_EBANDS], mut total: i32, skip_rsv: i32, mut intensity_rsv: i32, mut dual_stereo_rsv: i32,
    c: i32, lm: i32, dec: &mut RangeDecoder) -> Allocation {
    let mut out = Allocation {
        coded_bands: end,
        intensity: 0,
        dual_stereo: false,
        balance: 0,
        pulses: [0; NB_EBANDS],
        fine_quant: [0; NB_EBANDS],
        fine_priority: [0; NB_EBANDS],
    };
    let bits = &mut out.pulses;
    let ebits = &mut out.fine_quant;
    let fine_priority = &mut out.fine_priority;
    let alloc_floor = c << BITRES;
    let stereo = i32::from(c > 1);
    let log_m = lm << BITRES;
    let mut lo = 0;
    let mut hi = 1 << ALLOC_STEPS;
    for _ in 0..ALLOC_STEPS {
        let mid = (lo + hi) >> 1;
        let mut psum = 0;
        let mut done = false;
        for j in (start..end).rev() {
            let tmp = bits1[j] + ((mid * bits2[j]) >> ALLOC_STEPS);
            if tmp >= thresh[j] || done {
                done = true;
                psum += tmp.min(cap[j]);
            } else if tmp >= alloc_floor {
                psum += alloc_floor;
            }
        }
        if psum > total {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let mut psum = 0;
    let mut done = false;
    for j in (start..end).rev() {
        let mut tmp = bits1[j] + ((lo * bits2[j]) >> ALLOC_STEPS);
        if tmp < thresh[j] && !done {
            tmp = if tmp >= alloc_floor { alloc_floor } else { 0 };
        } else {
            done = true;
        }
        tmp = tmp.min(cap[j]);
        bits[j] = tmp;
        psum += tmp;
    }
    let mut coded_bands = end;
    loop {
        let j = coded_bands - 1;
        if j <= skip_start {
            total += skip_rsv;
            break;
        }
        let mut left = total - psum;
        let span = (eb(coded_bands) - eb(start)).max(1);
        let percoeff = left / span;
        left -= span * percoeff;
        let rem = (left - (eb(j) - eb(start))).max(0);
        let band_width = eb(coded_bands) - eb(j);
        let mut band_bits = bits[j] + percoeff * band_width + rem;
        if band_bits >= thresh[j].max(alloc_floor + (1 << BITRES)) {
            if dec.bit_logp(1) {
                break;
            }
            psum += 1 << BITRES;
            band_bits -= 1 << BITRES;
        }
        psum -= bits[j] + intensity_rsv;
        if intensity_rsv > 0 {
            intensity_rsv = i32::from(LOG2_FRAC_TABLE[(j - start).min(23)]);
        }
        psum += intensity_rsv;
        if band_bits >= alloc_floor {
            psum += alloc_floor;
            bits[j] = alloc_floor;
        } else {
            bits[j] = 0;
        }
        coded_bands -= 1;
    }
    let mut intensity = 0usize;
    if intensity_rsv > 0 {
        intensity = start + dec.uint((coded_bands + 1 - start) as u32) as usize;
    }
    if intensity <= start {
        total += dual_stereo_rsv;
        dual_stereo_rsv = 0;
    }
    let dual_stereo = dual_stereo_rsv > 0 && dec.bit_logp(1);
    let mut left = total - psum;
    let span = (eb(coded_bands) - eb(start)).max(1);
    let percoeff = left / span;
    left -= span * percoeff;
    for (j, b) in bits.iter_mut().enumerate().take(coded_bands).skip(start) {
        *b += percoeff * (eb(j + 1) - eb(j));
    }
    for (j, b) in bits.iter_mut().enumerate().take(coded_bands).skip(start) {
        let tmp = left.min(eb(j + 1) - eb(j));
        *b += tmp;
        left -= tmp;
    }
    let mut balance = 0;
    let mut j = start;
    while j < coded_bands {
        let n0 = eb(j + 1) - eb(j);
        let n = n0 << lm;
        bits[j] += balance;
        let mut excess;
        if n > 1 {
            excess = (bits[j] - cap[j]).max(0);
            bits[j] -= excess;
            let den = c * n + i32::from(c == 2 && n > 2 && !dual_stereo && j < intensity);
            let nc_log_n = den * (i32::from(LOG_N[j]) + log_m);
            let mut offset = (nc_log_n >> 1) - den * FINE_OFFSET;
            if n == 2 {
                offset += den << BITRES >> 2;
            }
            if bits[j] + offset < (den * 2) << BITRES {
                offset += nc_log_n >> 2;
            } else if bits[j] + offset < (den * 3) << BITRES {
                offset += nc_log_n >> 3;
            }
            ebits[j] = ((bits[j] + offset + (den << (BITRES - 1))) / (den << BITRES)).max(0);
            if c * ebits[j] > bits[j] >> BITRES {
                ebits[j] = bits[j] >> stereo >> BITRES;
            }
            ebits[j] = ebits[j].min(MAX_FINE_BITS);
            fine_priority[j] = i32::from(ebits[j] * (den << BITRES) >= bits[j] + offset);
            bits[j] -= (c * ebits[j]) << BITRES;
        } else {
            excess = (bits[j] - (c << BITRES)).max(0);
            bits[j] -= excess;
            ebits[j] = 0;
            fine_priority[j] = 1;
        }
        if excess > 0 {
            let extra_fine = (excess >> (stereo + BITRES as i32)).min(MAX_FINE_BITS - ebits[j]);
            ebits[j] += extra_fine;
            let extra_bits = (extra_fine * c) << BITRES;
            fine_priority[j] = i32::from(extra_bits >= excess - balance);
            excess -= extra_bits;
        }
        balance = excess;
        j += 1;
    }
    while j < end {
        ebits[j] = bits[j] >> stereo >> BITRES;
        bits[j] = 0;
        fine_priority[j] = i32::from(ebits[j] < 1);
        j += 1;
    }
    out.coded_bands = coded_bands;
    out.intensity = intensity;
    out.dual_stereo = dual_stereo;
    out.balance = balance;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pseudo_pulses_double_every_eight() {
        assert_eq!((0..8).map(get_pulses).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(get_pulses(8), 8);
        assert_eq!(get_pulses(15), 15);
        assert_eq!(get_pulses(16), 16);
        assert_eq!(get_pulses(17), 18);
        assert_eq!(get_pulses(24), 32);
    }

    #[test]
    fn pulses_and_bits_round_trip() {
        // For each band and size, the pulses chosen for a pulse count's exact cost cost the same (counts can share a
        // cost: a one-sample band's pulses cost only a sign)
        for band in 0..NB_EBANDS {
            for lm in 0..4 {
                let entries = i32::from(cache(band, lm)[0]);
                for q in 1..=entries {
                    let bits = pulses2bits(band, lm, q);
                    assert_eq!(pulses2bits(band, lm, bits2pulses(band, lm, bits)), bits, "band {band} lm {lm} q {q}");
                }
            }
        }
    }

    #[test]
    fn allocation_never_gives_more_than_it_has() {
        for &(total, c, lm) in &[(0, 1, 0), (200 << 3, 1, 3), ((1275 * 8) << 3, 2, 3), (40 << 3, 2, 1)] {
            let mut cap = [0; NB_EBANDS];
            for (i, slot) in cap.iter_mut().enumerate() {
                let n = (eb(i + 1) - eb(i)) << lm;
                *slot = ((i32::from(super::super::tables::CACHE_CAPS[NB_EBANDS * (2 * lm as usize + c as usize - 1) + i]) + 64) * c * n) >> 2;
            }
            let bytes = [0x55u8; 64];
            let mut dec = RangeDecoder::new(&bytes);
            let a = compute_allocation(0, NB_EBANDS, &[0; NB_EBANDS], &cap, 5, total, c, lm, &mut dec);
            assert!(a.coded_bands <= NB_EBANDS);
            let spent: i32 = (0..NB_EBANDS).map(|j| a.pulses[j] + ((c * a.fine_quant[j]) << BITRES)).sum();
            assert!(spent <= total + (8 << BITRES), "{spent} of {total}");
            assert!(a.fine_quant.iter().all(|&f| (0..=MAX_FINE_BITS).contains(&f)));
            assert!(a.pulses.iter().all(|&p| p >= 0));
        }
    }
}
