//! FLAC (RFC 9639) decoded to samples, with no dependencies: the stream's information, then its frames one at a
//! time (`Reader::next_block`) or all at once (`decode`). Every subframe kind (constant, verbatim, fixed and linear
//! predictive), both residual codings with escapes, the stereo decorrelations, wasted bits, every block size and
//! sample rate code, and bit depths from 4 to 32 are decoded; each frame's header and body are checked by their CRCs.
//! Samples come out as `f32` from -1 to 1, interleaved (one of each channel in turn), as audio output takes them.

use std::fmt;

/// Decoded sound: its rate, its channels, and its samples interleaved.
#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: u16,
    /// One sample of each channel in turn, from -1 to 1.
    pub samples: Vec<f32>,
}

impl Audio {
    /// Samples a channel has (frames: one sample of every channel each).
    pub fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels.max(1))
    }
}

/// The stream's information (its `STREAMINFO` block).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u32,
    /// Samples each channel has in all, when the encoder knew (0 when it didn't).
    pub total_frames: u64,
    pub max_block_size: u16,
}

/// Why a stream couldn't be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlacError {
    /// Not a FLAC stream (no `fLaC` at its start, or no `STREAMINFO` first).
    NotFlac,
    /// It ends before what it says it holds.
    Truncated,
    /// A frame's header or body that can't be right: a reserved code, a CRC that doesn't match, a sample size or block
    /// size it can't have. Which, in words.
    Corrupt(&'static str),
    /// It decodes to more sound than is held at once.
    TooLong,
}

impl fmt::Display for FlacError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FlacError::NotFlac => write!(f, "This isn't a FLAC file."),
            FlacError::Truncated => write!(f, "The FLAC file ends early."),
            FlacError::Corrupt(what) => write!(f, "The FLAC file is damaged: {what}."),
            FlacError::TooLong => write!(f, "The FLAC file is too long to decode whole."),
        }
    }
}

impl std::error::Error for FlacError {}

/// Reads bits, most significant first, as FLAC writes them.
struct Bits<'a> {
    data: &'a [u8],
    /// Where the next bit is, in bits.
    at: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, at: 0 }
    }

    fn byte_at(&self) -> usize {
        self.at / 8
    }

    fn align(&mut self) {
        self.at = self.at.div_ceil(8) * 8;
    }

    /// `n` bits (at most 64) as an unsigned number.
    fn read(&mut self, n: u32) -> Result<u64, FlacError> {
        if n == 0 {
            return Ok(0);
        }
        if self.at + n as usize > self.data.len() * 8 {
            return Err(FlacError::Truncated);
        }
        let mut value = 0u64;
        let mut left = n;
        while left > 0 {
            let byte = self.data[self.at / 8];
            let used = (self.at % 8) as u32;
            let take = (8 - used).min(left);
            let bits = (u64::from(byte) >> (8 - used - take)) & ((1u64 << take) - 1);
            value = (value << take) | bits;
            self.at += take as usize;
            left -= take;
        }
        Ok(value)
    }

    fn read_u32(&mut self, n: u32) -> Result<u32, FlacError> {
        self.read(n).map(|v| v as u32)
    }

    /// `n` bits as a two's complement signed number.
    fn read_signed(&mut self, n: u32) -> Result<i64, FlacError> {
        if n == 0 {
            return Ok(0);
        }
        let v = self.read(n)?;
        let shift = 64 - n;
        Ok(((v << shift) as i64) >> shift)
    }

    /// Zeros up to a one: how many.
    fn read_unary(&mut self) -> Result<u32, FlacError> {
        let mut count = 0;
        loop {
            let byte_at = self.at / 8;
            let Some(&byte) = self.data.get(byte_at) else { return Err(FlacError::Truncated) };
            let used = self.at % 8;
            // (What's left of the byte at once)
            let rest = u32::from(byte << used);
            if rest == 0 {
                count += 8 - used as u32;
                self.at = (byte_at + 1) * 8;
                continue;
            }
            let zeros = rest.leading_zeros() - 24;
            count += zeros;
            self.at += zeros as usize + 1;
            return Ok(count);
        }
    }
}

/// CRC-8 with the polynomial FLAC's frame headers use (x^8 + x^2 + x + 1).
fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

/// CRC-16 with the polynomial FLAC's frames use (x^16 + x^15 + x^2 + 1), a byte at a time from a table: every byte
/// of every frame goes through it.
fn crc16(data: &[u8]) -> u16 {
    const TABLE: [u16; 256] = {
        let mut table = [0u16; 256];
        let mut byte = 0;
        while byte < 256 {
            let mut crc = (byte as u16) << 8;
            let mut bit = 0;
            while bit < 8 {
                crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x8005 } else { crc << 1 };
                bit += 1;
            }
            table[byte] = crc;
            byte += 1;
        }
        table
    };
    data.iter().fold(0u16, |crc, &b| (crc << 8) ^ TABLE[usize::from((crc >> 8) as u8 ^ b)])
}

/// Reads a FLAC stream's information, then its frames one at a time.
pub struct Reader<'a> {
    data: &'a [u8],
    /// Where the next frame starts.
    at: usize,
    pub info: StreamInfo,
}

/// How a frame's two channels are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stereo {
    Independent,
    LeftSide,
    SideRight,
    MidSide,
}

impl<'a> Reader<'a> {
    /// Reads the stream's metadata, up to its first frame.
    pub fn new(data: &'a [u8]) -> Result<Reader<'a>, FlacError> {
        if data.get(0..4) != Some(b"fLaC") {
            return Err(FlacError::NotFlac);
        }
        let mut at = 4;
        let mut info = None;
        loop {
            let header = data.get(at..at + 4).ok_or(FlacError::Truncated)?;
            let last = header[0] & 0x80 != 0;
            let kind = header[0] & 0x7f;
            let len = usize::from(header[1]) << 16 | usize::from(header[2]) << 8 | usize::from(header[3]);
            let body = data.get(at + 4..at + 4 + len).ok_or(FlacError::Truncated)?;
            if kind == 0 {
                let mut b = Bits::new(body);
                let _min_block = b.read_u32(16)?;
                let max_block = b.read_u32(16)? as u16;
                let _min_frame = b.read_u32(24)?;
                let _max_frame = b.read_u32(24)?;
                let sample_rate = b.read_u32(20)?;
                let channels = b.read_u32(3)? as u16 + 1;
                let bits_per_sample = b.read_u32(5)? + 1;
                let total_frames = b.read(36)?;
                info = Some(StreamInfo { sample_rate, channels, bits_per_sample, total_frames, max_block_size: max_block });
            } else if info.is_none() {
                return Err(FlacError::NotFlac);
            }
            at += 4 + len;
            if last {
                break;
            }
        }
        Ok(Reader { data, at, info: info.ok_or(FlacError::NotFlac)? })
    }

    /// The next frame's samples, interleaved, from -1 to 1; None at the stream's end.
    pub fn next_block(&mut self) -> Option<Result<Vec<f32>, FlacError>> {
        if self.at + 2 > self.data.len() {
            return None;
        }
        Some(self.frame())
    }

    fn frame(&mut self) -> Result<Vec<f32>, FlacError> {
        let start = self.at;
        let data = &self.data[start..];
        let mut b = Bits::new(data);
        if b.read(14)? != 0b11_1111_1111_1110 {
            return Err(FlacError::Corrupt("a frame doesn't start where one should"));
        }
        let _reserved = b.read(1)?;
        let _variable = b.read(1)?;
        let block_code = b.read_u32(4)?;
        let rate_code = b.read_u32(4)?;
        let channel_code = b.read_u32(4)?;
        let size_code = b.read_u32(3)?;
        let _reserved = b.read(1)?;
        // The frame or sample number, coded as UTF-8 is (up to 7 bytes)
        let first = b.read_u32(8)?;
        let more = (first as u8).leading_ones();
        if more == 1 || more > 7 {
            return Err(FlacError::Corrupt("a frame's number can't be read"));
        }
        for _ in 1..more {
            if b.read_u32(8)? & 0xc0 != 0x80 {
                return Err(FlacError::Corrupt("a frame's number can't be read"));
            }
        }
        let block_size = match block_code {
            0 => return Err(FlacError::Corrupt("a block size code is reserved")),
            1 => 192,
            2..=5 => 576 << (block_code - 2),
            6 => b.read_u32(8)? + 1,
            7 => b.read_u32(16)? + 1,
            _ => 256 << (block_code - 8),
        } as usize;
        // (The rate is the stream's, which a frame's only repeats; its extra bytes are read past)
        match rate_code {
            12 => {
                b.read(8)?;
            }
            13 | 14 => {
                b.read(16)?;
            }
            15 => return Err(FlacError::Corrupt("a sample rate code is reserved")),
            _ => {}
        }
        let bits = match size_code {
            0 => self.info.bits_per_sample,
            1 => 8,
            2 => 12,
            4 => 16,
            5 => 20,
            6 => 24,
            7 => 32,
            _ => return Err(FlacError::Corrupt("a sample size code is reserved")),
        };
        let (channels, stereo) = match channel_code {
            0..=7 => (channel_code as usize + 1, Stereo::Independent),
            8 => (2, Stereo::LeftSide),
            9 => (2, Stereo::SideRight),
            10 => (2, Stereo::MidSide),
            _ => return Err(FlacError::Corrupt("a channel code is reserved")),
        };
        let header_len = b.byte_at();
        let crc = b.read_u32(8)? as u8;
        if crc8(&data[..header_len]) != crc {
            return Err(FlacError::Corrupt("a frame header's CRC doesn't match"));
        }
        // (Its samples are given one of each of the stream's channels in turn: a frame of fewer or more would put
        // every sample after it in the wrong channel)
        if channels != usize::from(self.info.channels) {
            return Err(FlacError::Corrupt("a frame doesn't have the stream's channels"));
        }
        let mut decoded: Vec<Vec<i64>> = Vec::with_capacity(channels);
        for channel in 0..channels {
            // The side channel has a bit more than the others
            let side = matches!((stereo, channel), (Stereo::LeftSide, 1) | (Stereo::SideRight, 0) | (Stereo::MidSide, 1));
            decoded.push(subframe(&mut b, block_size, bits + u32::from(side))?);
        }
        b.align();
        let body_len = b.byte_at();
        let crc = b.read_u32(16)? as u16;
        if crc16(&data[..body_len]) != crc {
            return Err(FlacError::Corrupt("a frame's CRC doesn't match"));
        }
        self.at = start + b.byte_at();
        match stereo {
            Stereo::Independent => {}
            Stereo::LeftSide => {
                for i in 0..block_size {
                    decoded[1][i] = decoded[0][i].wrapping_sub(decoded[1][i]);
                }
            }
            Stereo::SideRight => {
                for i in 0..block_size {
                    decoded[0][i] = decoded[0][i].wrapping_add(decoded[1][i]);
                }
            }
            Stereo::MidSide => {
                for i in 0..block_size {
                    let (mid, side) = (decoded[0][i], decoded[1][i]);
                    let mid = (mid << 1) | (side & 1);
                    decoded[0][i] = mid.wrapping_add(side) >> 1;
                    decoded[1][i] = mid.wrapping_sub(side) >> 1;
                }
            }
        }
        let scale = 1.0 / (1u64 << (bits - 1)) as f32;
        let mut out = Vec::with_capacity(block_size * channels);
        for i in 0..block_size {
            for channel in &decoded {
                out.push(channel[i] as f32 * scale);
            }
        }
        Ok(out)
    }
}

/// One channel's subframe: `block_size` samples of `bits` bits.
fn subframe(b: &mut Bits, block_size: usize, bits: u32) -> Result<Vec<i64>, FlacError> {
    if b.read(1)? != 0 {
        return Err(FlacError::Corrupt("a subframe's padding bit is set"));
    }
    let kind = b.read_u32(6)?;
    let wasted = if b.read(1)? == 1 { b.read_unary()? + 1 } else { 0 };
    if wasted >= bits {
        return Err(FlacError::Corrupt("a subframe wastes every bit"));
    }
    let bits = bits - wasted;
    let mut samples = match kind {
        0 => vec![b.read_signed(bits)?; block_size],
        1 => (0..block_size).map(|_| b.read_signed(bits)).collect::<Result<_, _>>()?,
        8..=12 => {
            let order = (kind - 8) as usize;
            let mut s = warm_up(b, order, bits, block_size)?;
            residual(b, &mut s, order, block_size)?;
            fixed(&mut s, order);
            s
        }
        32..=63 => {
            let order = (kind - 31) as usize;
            let mut s = warm_up(b, order, bits, block_size)?;
            let precision = b.read_u32(4)? + 1;
            if precision == 16 {
                return Err(FlacError::Corrupt("a predictor's precision is the reserved one"));
            }
            let shift = b.read_signed(5)?;
            if shift < 0 {
                return Err(FlacError::Corrupt("a predictor shifts by a negative amount"));
            }
            let coefficients: Vec<i64> = (0..order).map(|_| b.read_signed(precision)).collect::<Result<_, _>>()?;
            residual(b, &mut s, order, block_size)?;
            lpc(&mut s, &coefficients, shift as u32);
            s
        }
        _ => return Err(FlacError::Corrupt("a subframe's kind is reserved")),
    };
    if wasted > 0 {
        for s in &mut samples {
            *s <<= wasted;
        }
    }
    Ok(samples)
}

/// The first `order` samples, as they are, with room for the rest.
fn warm_up(b: &mut Bits, order: usize, bits: u32, block_size: usize) -> Result<Vec<i64>, FlacError> {
    if order > block_size {
        return Err(FlacError::Corrupt("a predictor's order is more than its block"));
    }
    let mut s = Vec::with_capacity(block_size);
    for _ in 0..order {
        s.push(b.read_signed(bits)?);
    }
    Ok(s)
}

/// The residual after the warm-up samples: Rice coded in partitions, a partition escaped to plain numbers.
fn residual(b: &mut Bits, s: &mut Vec<i64>, order: usize, block_size: usize) -> Result<(), FlacError> {
    let method = b.read_u32(2)?;
    let (param_bits, escape) = match method {
        0 => (4, 15),
        1 => (5, 31),
        _ => return Err(FlacError::Corrupt("a residual's coding is reserved")),
    };
    let partition_order = b.read_u32(4)?;
    let partitions = 1usize << partition_order;
    if !block_size.is_multiple_of(partitions) || block_size >> partition_order < order {
        return Err(FlacError::Corrupt("a residual's partitions don't fit its block"));
    }
    for p in 0..partitions {
        let count = (block_size >> partition_order) - if p == 0 { order } else { 0 };
        let param = b.read_u32(param_bits)?;
        if param == escape {
            let raw = b.read_u32(5)?;
            for _ in 0..count {
                s.push(b.read_signed(raw)?);
            }
        } else {
            for _ in 0..count {
                let high = u64::from(b.read_unary()?);
                let value = (high << param) | b.read(param)?;
                s.push(((value >> 1) as i64) ^ -((value & 1) as i64));
            }
        }
    }
    Ok(())
}

/// Undoes a fixed predictor of `order`, in place: each residual becomes its sample. (Wrapping, as a damaged stream's
/// residuals can be anything: a valid one never comes near the limits, and a damaged one must not panic.)
fn fixed(s: &mut [i64], order: usize) {
    for i in order..s.len() {
        let at = |back: usize| s[i - back];
        let predicted = match order {
            0 => 0,
            1 => at(1),
            2 => at(1).wrapping_mul(2).wrapping_sub(at(2)),
            3 => at(1).wrapping_mul(3).wrapping_sub(at(2).wrapping_mul(3)).wrapping_add(at(3)),
            _ => at(1).wrapping_mul(4).wrapping_sub(at(2).wrapping_mul(6)).wrapping_add(at(3).wrapping_mul(4)).wrapping_sub(at(4)),
        };
        s[i] = s[i].wrapping_add(predicted);
    }
}

/// Undoes a linear predictor, in place (wrapping, as `fixed` does).
fn lpc(s: &mut [i64], coefficients: &[i64], shift: u32) {
    let order = coefficients.len();
    for i in order..s.len() {
        let mut sum = 0i64;
        for (j, c) in coefficients.iter().enumerate() {
            sum = sum.wrapping_add(c.wrapping_mul(s[i - 1 - j]));
        }
        s[i] = s[i].wrapping_add(sum >> shift);
    }
}

/// The most samples a whole sound decodes to (all channels: 4 GB of them, about three hours of 48 kHz stereo). A few
/// kilobytes of a crafted file can ask for far more than any computer holds, and running out ends the whole program.
const MOST_SAMPLES: usize = 1 << 30;

/// Adds `more` to the sound decoded, or says it's too long: past `most`, or more than there's memory for.
fn add(samples: &mut Vec<f32>, more: &[f32], most: usize) -> Result<(), FlacError> {
    if samples.len().saturating_add(more.len()) > most || samples.try_reserve(more.len()).is_err() {
        return Err(FlacError::TooLong);
    }
    samples.extend_from_slice(more);
    Ok(())
}

/// Decodes a whole FLAC stream.
pub fn decode(data: &[u8]) -> Result<Audio, FlacError> {
    decode_within(data, MOST_SAMPLES)
}

fn decode_within(data: &[u8], most: usize) -> Result<Audio, FlacError> {
    let mut reader = Reader::new(data)?;
    let info = reader.info;
    // (Room made ahead for what the header says, but never more than the data could plausibly hold: the header's a
    // field of the file's, and a crafted one asked for half a terabyte)
    let said = (info.total_frames as usize).saturating_mul(usize::from(info.channels));
    let mut samples = Vec::with_capacity(said.min(data.len().saturating_mul(4)));
    while let Some(block) = reader.next_block() {
        add(&mut samples, &block?, most)?;
    }
    Ok(Audio { sample_rate: info.sample_rate, channels: info.channels, samples })
}

#[cfg(test)]
mod tests {

    /// A STREAMINFO claiming an enormous length makes no room for it ahead (it asked for 515 GB and aborted).
    #[test]
    fn a_claimed_length_makes_no_huge_room_ahead() {
        let mut data = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/stereo16_lpc.flac")).unwrap();
        // STREAMINFO's total samples: the low 36 bits at bytes 21..26 of the file (after "fLaC" and the block header)
        data[21] |= 0x0F;
        data[22..26].copy_from_slice(&[0xFF; 4]);
        assert!(decode(&data).is_ok_and(|a| !a.samples.is_empty()), "decoded as far as it goes");
    }

    use super::*;

    /// A sound past the most kept is an error, not all the memory there is (52 KB of blocks of one value asked for
    /// over 4 GB, and aborted).
    #[test]
    fn a_sound_too_long_is_refused() {
        let data = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/stereo16_lpc.flac")).unwrap();
        let whole = decode(&data).unwrap().samples.len();
        assert_eq!(decode_within(&data, whole).map(|a| a.samples.len()), Ok(whole));
        assert_eq!(decode_within(&data, whole - 1).map(|a| a.samples.len()), Err(FlacError::TooLong));
    }

    /// A frame of two channels in a stream that says it has one is damage: its samples would be given as one
    /// channel's, twice as long.
    #[test]
    fn a_frame_with_other_channels_than_the_stream_is_damaged() {
        let mut data = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/stereo16_lpc.flac")).unwrap();
        assert_eq!(decode(&data).map(|a| a.channels), Ok(2));
        // STREAMINFO's channels, less one: three bits of byte 20 (after the rate's last four)
        data[20] &= 0xF1;
        assert_eq!(decode(&data).map(|a| a.channels), Err(FlacError::Corrupt("a frame doesn't have the stream's channels")));
    }

    /// A damaged stream's residuals and coefficients can be anything: predicting from them wraps rather than panics
    /// (a FLAC track in a damaged Matroska file crashed the app that previewed it).
    #[test]
    fn a_damaged_streams_predictors_wrap_rather_than_panic() {
        let mut s = [i64::MAX, i64::MIN, i64::MAX, i64::MIN, 7];
        lpc(&mut s, &[i64::from(i32::MAX), -3], 0);
        for order in 0..=4 {
            let mut s = [i64::MAX, i64::MIN, i64::MAX, i64::MIN, i64::MAX, 7];
            fixed(&mut s, order);
        }
        // (A valid stream's predictions are as they were)
        let mut s = [10, 20, 1, 1];
        fixed(&mut s, 2);
        assert_eq!(s, [10, 20, 31, 43]);
        let mut s = [4, 2, 1];
        lpc(&mut s, &[2, 1], 1);
        assert_eq!(s, [4, 2, 1 + ((2 * 2 + 4) >> 1)]);
    }

    #[test]
    fn bits_are_read_most_significant_first_and_unary_counts_zeros() {
        let mut b = Bits::new(&[0b1011_0000, 0b0000_0001, 0b1000_0000]);
        assert_eq!(b.read(3).unwrap(), 0b101);
        assert_eq!(b.read_signed(2).unwrap(), -2);
        assert_eq!(b.read_unary().unwrap(), 10);
        assert_eq!(b.read(1).unwrap(), 1);
        assert_eq!(b.read(8), Err(FlacError::Truncated));
    }

    #[test]
    fn crcs_match_flacs() {
        // (The check values of CRC-8 and CRC-16 with these polynomials, for "123456789")
        assert_eq!(crc8(b"123456789"), 0xf4);
        assert_eq!(crc16(b"123456789"), 0xfee8);
    }

    #[test]
    fn predictors_turn_residuals_back_into_samples() {
        let mut s = vec![1, 2, 0, 0, 0];
        fixed(&mut s, 2);
        assert_eq!(s, [1, 2, 3, 4, 5]);
        let mut s = vec![10, 0, 1, -1];
        lpc(&mut s, &[2], 1);
        assert_eq!(s, [10, 10, 11, 10]);
    }

    #[test]
    fn what_isnt_flac_says_so() {
        assert_eq!(decode(b"RIFF....WAVE").map(|_| ()), Err(FlacError::NotFlac));
        assert_eq!(decode(b"fLaC\x00\x00").map(|_| ()), Err(FlacError::Truncated));
    }
}
