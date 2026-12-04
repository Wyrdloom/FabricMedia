//! The range decoder (RFC 6716 section 4.1, `entdec.c`): every symbol in an Opus frame, SILK's and CELT's alike, is
//! read with it. Symbols come from the start of the frame; raw bits (`bits`) come from its end, backwards. Reading past
//! the end gives zeros, as the reference does, so a damaged frame decodes to something rather than failing.

/// Bits used for the range-coded part of a uniform integer.
const UINT_BITS: u32 = 8;
/// Fractional bits in `tell_frac`'s answer (eighths of a bit).
pub const BITRES: u32 = 3;
const SYM_BITS: u32 = 8;
const CODE_BITS: u32 = 32;
const SYM_MAX: u32 = (1 << SYM_BITS) - 1;
const CODE_TOP: u32 = 1 << (CODE_BITS - 1);
const CODE_BOT: u32 = CODE_TOP >> SYM_BITS;
const CODE_EXTRA: u32 = (CODE_BITS - 2) % SYM_BITS + 1;
const WINDOW_SIZE: u32 = 32;

/// The number of bits needed to write `v` (0 for 0).
pub fn ilog(v: u32) -> i32 {
    (32 - v.leading_zeros()) as i32
}

/// A range decoder over one frame's bytes.
#[derive(Clone, Debug)]
pub struct RangeDecoder<'a> {
    buf: &'a [u8],
    /// The bytes it reads from (less than the buffer once a redundant frame's bytes are taken off its end).
    pub storage: u32,
    end_offs: u32,
    end_window: u32,
    nend_bits: u32,
    /// Whole bits read so far, not counting those still in the range.
    pub nbits_total: i32,
    offs: u32,
    /// The size of the current range.
    pub rng: u32,
    val: u32,
    ext: u32,
    rem: u32,
    /// Set when a uniform integer read out of range.
    pub error: bool,
}

impl<'a> RangeDecoder<'a> {
    pub fn new(buf: &'a [u8]) -> RangeDecoder<'a> {
        let storage = buf.len().min(u32::MAX as usize) as u32;
        let mut d = RangeDecoder {
            buf,
            storage,
            end_offs: 0,
            end_window: 0,
            nend_bits: 0,
            nbits_total: (CODE_BITS + 1 - ((CODE_BITS - CODE_EXTRA) / SYM_BITS) * SYM_BITS) as i32,
            offs: 0,
            rng: 1 << CODE_EXTRA,
            val: 0,
            ext: 0,
            rem: 0,
            error: false,
        };
        d.rem = d.read_byte();
        d.val = d.rng - 1 - (d.rem >> (SYM_BITS - CODE_EXTRA));
        d.normalize();
        d
    }

    fn read_byte(&mut self) -> u32 {
        if self.offs < self.storage {
            let b = self.buf.get(self.offs as usize).copied().unwrap_or(0);
            self.offs += 1;
            u32::from(b)
        } else {
            0
        }
    }

    fn read_byte_from_end(&mut self) -> u32 {
        if self.end_offs < self.storage {
            self.end_offs += 1;
            u32::from(self.buf.get((self.storage - self.end_offs) as usize).copied().unwrap_or(0))
        } else {
            0
        }
    }

    fn normalize(&mut self) {
        while self.rng <= CODE_BOT {
            self.nbits_total = self.nbits_total.wrapping_add(SYM_BITS as i32);
            self.rng <<= SYM_BITS;
            let mut sym = self.rem;
            self.rem = self.read_byte();
            sym = ((sym << SYM_BITS) | self.rem) >> (SYM_BITS - CODE_EXTRA);
            self.val = (self.val.wrapping_shl(SYM_BITS).wrapping_add(SYM_MAX & !sym)) & (CODE_TOP - 1);
        }
    }

    /// The bits used so far, rounded up.
    pub fn tell(&self) -> i32 {
        self.nbits_total - ilog(self.rng)
    }

    /// The bits used so far in eighths of a bit, rounded up.
    pub fn tell_frac(&self) -> i32 {
        let nbits = self.nbits_total.wrapping_shl(BITRES);
        let mut l = ilog(self.rng);
        let mut r = self.rng >> (l - 16).max(0);
        for _ in 0..BITRES {
            r = (r * r) >> 15;
            let b = (r >> 16) as i32;
            l = (l << 1) | b;
            r >>= b;
        }
        nbits.wrapping_sub(l)
    }

    /// The cumulative frequency of the next symbol, out of `ft`; `update` must follow.
    pub fn decode(&mut self, ft: u32) -> u32 {
        let ft = ft.max(1);
        self.ext = (self.rng / ft).max(1);
        let s = self.val / self.ext;
        ft - (s + 1).min(ft)
    }

    /// As `decode`, out of `1 << bits`.
    pub fn decode_bin(&mut self, bits: u32) -> u32 {
        self.ext = (self.rng >> bits).max(1);
        let s = self.val / self.ext;
        (1u32 << bits) - (s + 1).min(1 << bits)
    }

    /// Takes the symbol `decode` found, which covers `fl..fh` of `ft`.
    pub fn update(&mut self, fl: u32, fh: u32, ft: u32) {
        let s = self.ext.wrapping_mul(ft.wrapping_sub(fh));
        self.val = self.val.wrapping_sub(s);
        self.rng = if fl > 0 { self.ext.wrapping_mul(fh.wrapping_sub(fl)) } else { self.rng.wrapping_sub(s) };
        if self.rng == 0 {
            // (only damaged input gets here; keep going rather than stall)
            self.rng = 1;
            self.error = true;
        }
        self.normalize();
    }

    /// A bit that is 1 with a probability of `1 / (1 << logp)`.
    pub fn bit_logp(&mut self, logp: u32) -> bool {
        let r = self.rng;
        let d = self.val;
        let s = r >> logp;
        let ret = d < s;
        if !ret {
            self.val = d - s;
        }
        self.rng = if ret { s } else { r - s };
        if self.rng == 0 {
            self.rng = 1;
            self.error = true;
        }
        self.normalize();
        ret
    }

    /// A symbol from an inverse cumulative table (each entry `1 << ftb` less the frequency of the symbols up to it,
    /// ending with 0). A table that ends early gives its last symbol.
    pub fn icdf(&mut self, icdf: &[u8], ftb: u32) -> usize {
        let mut s = self.rng;
        let d = self.val;
        let r = s >> ftb;
        let mut ret = 0usize;
        let mut t;
        loop {
            t = s;
            s = r.wrapping_mul(u32::from(icdf.get(ret).copied().unwrap_or(0)));
            if d >= s || ret + 1 >= icdf.len() {
                break;
            }
            ret += 1;
        }
        if d < s {
            // (a table without its closing 0)
            s = 0;
        }
        self.val = d - s;
        self.rng = t - s;
        if self.rng == 0 {
            self.rng = 1;
            self.error = true;
        }
        self.normalize();
        ret
    }

    /// A whole number from 0 to `ft - 1`, all equally likely.
    pub fn uint(&mut self, ft: u32) -> u32 {
        if ft <= 1 {
            return 0;
        }
        let ft1 = ft - 1;
        let mut ftb = ilog(ft1) as u32;
        if ftb > UINT_BITS {
            ftb -= UINT_BITS;
            let f = (ft1 >> ftb) + 1;
            let s = self.decode(f);
            self.update(s, s + 1, f);
            let t = (s << ftb) | self.bits(ftb);
            if t <= ft1 {
                return t;
            }
            self.error = true;
            ft1
        } else {
            let s = self.decode(ft);
            self.update(s, s + 1, ft);
            s
        }
    }

    /// `n` raw bits (at most 25) from the end of the frame.
    pub fn bits(&mut self, n: u32) -> u32 {
        let n = n.min(25);
        let mut window = self.end_window;
        let mut available = self.nend_bits;
        if available < n {
            loop {
                window |= self.read_byte_from_end() << available;
                available += SYM_BITS;
                if available > WINDOW_SIZE - SYM_BITS {
                    break;
                }
            }
        }
        let ret = window & ((1u32 << n) - 1);
        window = window.checked_shr(n).unwrap_or(0);
        available -= n;
        self.end_window = window;
        self.nend_bits = available;
        self.nbits_total = self.nbits_total.wrapping_add(n as i32);
        ret
    }

    /// The final range, which an encoder's matches when the frame was read as it was written.
    pub fn final_range(&self) -> u32 {
        self.rng
    }
}

/// A Laplace-distributed value (CELT's coarse energy, RFC 6716 section 4.3.2.1): `fs` the probability of 0 and
/// `decay` how fast the rest fall off, both in 1/32768ths.
pub fn laplace(dec: &mut RangeDecoder, fs: u32, decay: i32) -> i32 {
    const MINP: u32 = 1;
    const NMIN: u32 = 16;
    let mut val = 0i32;
    let fm = dec.decode_bin(15);
    let mut fl = 0u32;
    let mut fs = fs;
    if fm >= fs {
        val += 1;
        fl = fs;
        let ft = 32768u32.saturating_sub(MINP * (2 * NMIN)).saturating_sub(fs);
        fs = ((ft as u64 * (16384 - decay).max(0) as u64) >> 15) as u32 + MINP;
        while fs > MINP && fm >= fl + 2 * fs {
            fs *= 2;
            fl += fs;
            fs = (((fs - 2 * MINP) as u64 * decay.max(0) as u64) >> 15) as u32;
            fs += MINP;
            val += 1;
        }
        if fs <= MINP {
            let di = (fm - fl) >> 1;
            val += di as i32;
            fl += 2 * di * MINP;
        }
        if fm < fl + fs {
            val = -val;
        } else {
            fl += fs;
        }
    }
    let fh = (fl + fs).min(32768);
    let fl = fl.min(fh.saturating_sub(1));
    dec.update(fl, fh, 32768);
    val
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_decoder_has_used_one_bit() {
        let d = RangeDecoder::new(&[0, 0, 0, 0]);
        assert_eq!(d.tell(), 1);
        assert_eq!(d.tell_frac(), 8);
    }

    #[test]
    fn bits_come_from_the_end_least_significant_first() {
        // The last byte is read first: 0xA5 = 1010_0101, then 0x3C
        let mut d = RangeDecoder::new(&[0x00, 0x3C, 0xA5]);
        assert_eq!(d.bits(4), 0x5);
        assert_eq!(d.bits(4), 0xA);
        assert_eq!(d.bits(8), 0x3C);
        // Past the start: zeros
        assert_eq!(d.bits(8), 0);
    }

    #[test]
    fn a_first_byte_of_zero_reads_the_bottom_symbol() {
        // val starts at rng - 1 - (byte >> 1) and counts down from the top of the range: with byte 0 it sits at the
        // top, which is the first symbol of a uniform distribution, and a 1-in-2 bit reads as 0
        let mut d = RangeDecoder::new(&[0, 0, 0, 0]);
        assert_eq!(d.uint(4), 0);
        let mut d = RangeDecoder::new(&[0, 0, 0, 0]);
        assert!(!d.bit_logp(1));
    }

    #[test]
    fn a_first_byte_of_all_ones_reads_the_top_symbol() {
        // byte 0xFF puts val at 0, which is the last symbol of a uniform distribution and a 1 bit
        let mut d = RangeDecoder::new(&[0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(d.uint(4), 3);
        let mut d = RangeDecoder::new(&[0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(d.bit_logp(1));
    }

    #[test]
    fn icdf_reads_the_symbol_whose_interval_holds_the_value() {
        // A table of two symbols, 3/4 and 1/4: inverse cumulative {64, 0} out of 256 (ftb 8). With byte 0 val is at
        // the top (not below rng*64/256: symbol 0); with byte 0xFF it is 0, below it (symbol 1)
        let mut d = RangeDecoder::new(&[0x00; 4]);
        assert_eq!(d.icdf(&[64, 0], 8), 0);
        let mut d = RangeDecoder::new(&[0xFF; 4]);
        assert_eq!(d.icdf(&[64, 0], 8), 1);
    }

    #[test]
    fn hand_worked_values_match() {
        // [0x80, 0, 0, 0]: rng = 128, rem = 0x80, val = 127 - 64 = 63. Normalizing takes three bytes (rng 2^15,
        // 2^23, 2^31): the first gives sym = (0x80 << 8 | 0) >> 1 = 0x4000 and val = (63 << 8) + (255 & !0x4000)
        // = 16383, the next two val = (val << 8) + 255, so val = 0x3fff_ffff and 9 + 24 = 33 bits are counted, less
        // ilog(2^31) = 32: tell is 1. uint(2): ext = 2^30, s = val / 2^30 = 0, so the symbol is 2 - 1 = 1, and the
        // range halves to 2^30: tell is 2
        let mut d = RangeDecoder::new(&[0x80, 0, 0, 0]);
        assert_eq!(d.rng, 1 << 31);
        assert_eq!(d.tell(), 1);
        assert_eq!(d.uint(2), 1);
        // decoding that one bit used exactly one more bit
        assert_eq!(d.tell(), 2);
    }

    #[test]
    fn uint_above_eight_bits_uses_raw_bits() {
        // 65536 values: the top 8 bits range-coded, the low 8 raw from the end (the last byte, 0x2A)
        let mut d = RangeDecoder::new(&[0xFF, 0, 0, 0x2A]);
        let v = d.uint(1 << 16);
        assert_eq!(v & 0xFF, 0x2A);
        // and 1000 values: 2 raw bits, 0x2A's low two (10)
        let mut d = RangeDecoder::new(&[0xFF, 0, 0, 0x2A]);
        let v = d.uint(1000);
        assert!(v < 1000);
        assert_eq!(v & 3, 2);
    }

    #[test]
    fn reading_far_past_the_end_never_panics() {
        let mut d = RangeDecoder::new(&[]);
        for _ in 0..1000 {
            d.uint(300);
            d.bits(25);
            d.icdf(&[200, 100, 0], 8);
            d.bit_logp(15);
            laplace(&mut d, 72 << 7, 127 << 6);
        }
        assert!(d.tell() > 1000);
    }

    #[test]
    fn laplace_reads_zero_from_the_middle() {
        // Zero bytes put val at the top: decode_bin(15) gives 32768 - (val / 2^16 + 1) = 0, below fs, so 0
        let mut d = RangeDecoder::new(&[0, 0, 0, 0]);
        assert_eq!(laplace(&mut d, 72 << 7, 127 << 6), 0);
        // and 0xFF bytes put it at the bottom: 32767, past every step of the decay, so a large magnitude
        let mut d = RangeDecoder::new(&[0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(laplace(&mut d, 72 << 7, 127 << 6).abs() > 1);
    }
}
