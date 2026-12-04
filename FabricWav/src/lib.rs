//! WAV (RIFF WAVE) files decoded to samples: whole numbers of 8, 16, 24 and 32 bits and floating point of 32 and 64
//! bits, in the plain `fmt ` form and `WAVE_FORMAT_EXTENSIBLE`, with any number of channels. Samples come out as
//! `f32` from -1 to 1, interleaved (one of each channel in turn), as audio output takes them.
//!
//! ```
//! # fn main() -> Result<(), fabric_wav::WavError> {
//! # let bytes = fabric_wav::encode_f32(44_100, 1, &[0.0, 0.5]);
//! let audio = fabric_wav::decode(&bytes)?;
//! assert_eq!((audio.sample_rate, audio.channels, audio.frames()), (44_100, 1, 2));
//! # Ok(())
//! # }
//! ```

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

    /// How long it plays, in seconds.
    pub fn seconds(&self) -> f64 {
        self.frames() as f64 / f64::from(self.sample_rate.max(1))
    }
}

/// Why a file couldn't be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WavError {
    /// Not a RIFF WAVE file.
    NotWav,
    /// It ends before what it says it holds.
    Truncated,
    /// No `fmt ` chunk before the `data` chunk, or none at all.
    NoFormat,
    NoData,
    /// A sample format this doesn't decode (its format tag and bits per sample).
    Unsupported { format: u16, bits: u16 },
    /// A format that can't be right: no channels, no rate, or a block size that doesn't fit its samples.
    BadFormat,
}

impl fmt::Display for WavError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WavError::NotWav => write!(f, "This isn't a WAV file."),
            WavError::Truncated => write!(f, "The WAV file ends early."),
            WavError::NoFormat => write!(f, "The WAV file has no format."),
            WavError::NoData => write!(f, "The WAV file has no sound in it."),
            WavError::Unsupported { format, bits } => write!(f, "WAV samples of format {format:#06x} at {bits} bits can't be played."),
            WavError::BadFormat => write!(f, "The WAV file's format can't be right."),
        }
    }
}

impl std::error::Error for WavError {}

const PCM: u16 = 1;
const FLOAT: u16 = 3;
const EXTENSIBLE: u16 = 0xfffe;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The format a WAV file's samples are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Format {
    tag: u16,
    channels: u16,
    rate: u32,
    block: u16,
    bits: u16,
}

fn read_format(chunk: &[u8]) -> Result<Format, WavError> {
    let tag = u16_at(chunk, 0).ok_or(WavError::Truncated)?;
    let channels = u16_at(chunk, 2).ok_or(WavError::Truncated)?;
    let rate = u32_at(chunk, 4).ok_or(WavError::Truncated)?;
    let block = u16_at(chunk, 12).ok_or(WavError::Truncated)?;
    let bits = u16_at(chunk, 14).ok_or(WavError::Truncated)?;
    // WAVE_FORMAT_EXTENSIBLE names the real format in the first two bytes of its sub-format GUID
    let tag = if tag == EXTENSIBLE { u16_at(chunk, 24).ok_or(WavError::Truncated)? } else { tag };
    if channels == 0 || rate == 0 || bits == 0 {
        return Err(WavError::BadFormat);
    }
    let bytes = usize::from(bits.div_ceil(8));
    if usize::from(block) < bytes * usize::from(channels) {
        return Err(WavError::BadFormat);
    }
    match (tag, bits) {
        (PCM, 8 | 16 | 24 | 32) | (FLOAT, 32 | 64) => Ok(Format { tag, channels, rate, block, bits }),
        _ => Err(WavError::Unsupported { format: tag, bits }),
    }
}

/// One sample at the start of `b`, in `format`, from -1 to 1.
fn sample(b: &[u8], format: Format) -> f32 {
    match (format.tag, format.bits) {
        // 8 bits are unsigned, the middle at 128
        (PCM, 8) => (f32::from(b[0]) - 128.0) / 128.0,
        (PCM, 16) => f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0,
        (PCM, 24) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
        (PCM, 32) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        (FLOAT, 32) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        (FLOAT, 64) => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        _ => 0.0,
    }
}

/// Decodes a whole WAV file. A `data` chunk shorter than it says (a recording cut off) is decoded as far as it goes.
pub fn decode(bytes: &[u8]) -> Result<Audio, WavError> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(WavError::NotWav);
    }
    let mut at = 12;
    let mut format = None;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32_at(bytes, at + 4).ok_or(WavError::Truncated)? as usize;
        let body = at + 8;
        let end = body.saturating_add(size).min(bytes.len());
        match id {
            b"fmt " => format = Some(read_format(&bytes[body..end])?),
            b"data" => {
                let format = format.ok_or(WavError::NoFormat)?;
                let data = &bytes[body..end];
                let block = usize::from(format.block);
                let step = usize::from(format.bits.div_ceil(8));
                let frames = data.len() / block;
                let mut samples = Vec::with_capacity(frames * usize::from(format.channels));
                for frame in data.chunks_exact(block) {
                    for channel in 0..usize::from(format.channels) {
                        samples.push(sample(&frame[channel * step..], format));
                    }
                }
                return Ok(Audio { sample_rate: format.rate, channels: format.channels, samples });
            }
            _ => {}
        }
        // (Chunks are padded to an even length)
        at = body.saturating_add(size).saturating_add(size & 1);
    }
    Err(if format.is_some() { WavError::NoData } else { WavError::NoFormat })
}

/// A WAV file of 32-bit floating point samples (interleaved, `channels` of them each frame): for tests, and for sound
/// made to be saved.
pub fn encode_f32(sample_rate: u32, channels: u16, samples: &[f32]) -> Vec<u8> {
    let data = samples.len() * 4;
    let mut out = Vec::with_capacity(44 + data);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&FLOAT.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * u32::from(channels) * 4).to_le_bytes());
    out.extend_from_slice(&(channels * 4).to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data as u32).to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A WAV file with a `fmt ` chunk (`tag`, `channels`, `rate`, `bits`) and `data`, and a chunk before them to skip.
    fn wav(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8], extensible: bool) -> Vec<u8> {
        let block = channels * bits.div_ceil(8);
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&(if extensible { EXTENSIBLE } else { tag }).to_le_bytes());
        fmt.extend_from_slice(&channels.to_le_bytes());
        fmt.extend_from_slice(&rate.to_le_bytes());
        fmt.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
        fmt.extend_from_slice(&block.to_le_bytes());
        fmt.extend_from_slice(&bits.to_le_bytes());
        if extensible {
            fmt.extend_from_slice(&22u16.to_le_bytes());
            fmt.extend_from_slice(&bits.to_le_bytes());
            fmt.extend_from_slice(&0u32.to_le_bytes());
            fmt.extend_from_slice(&tag.to_le_bytes());
            fmt.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
        }
        let mut out = b"RIFF\0\0\0\0WAVE".to_vec();
        // (A chunk of odd length, padded, that isn't sound)
        out.extend_from_slice(b"LIST\x03\0\0\0abc\0");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        out.extend_from_slice(&fmt);
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn every_sample_format_decodes_to_the_same_sound() {
        let u8s = wav(PCM, 1, 8000, 8, &[128, 255, 0], false);
        assert_eq!(decode(&u8s).unwrap().samples, [0.0, 127.0 / 128.0, -1.0]);
        let i16s: Vec<u8> = [0i16, 16_384, -32_768].iter().flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(decode(&wav(PCM, 1, 8000, 16, &i16s, false)).unwrap().samples, [0.0, 0.5, -1.0]);
        let i24s = [0x00, 0x00, 0x40, 0x00, 0x00, 0x80];
        assert_eq!(decode(&wav(PCM, 1, 8000, 24, &i24s, true)).unwrap().samples, [0.5, -1.0]);
        let i32s: Vec<u8> = [1_073_741_824i32].iter().flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(decode(&wav(PCM, 1, 8000, 32, &i32s, false)).unwrap().samples, [0.5]);
        let f64s: Vec<u8> = [0.25f64].iter().flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(decode(&wav(FLOAT, 1, 8000, 64, &f64s, false)).unwrap().samples, [0.25]);
        let made = encode_f32(48_000, 2, &[0.5, -0.5, 0.25, -0.25]);
        let audio = decode(&made).unwrap();
        assert_eq!((audio.sample_rate, audio.channels, audio.frames(), audio.samples), (48_000, 2, 2, vec![0.5, -0.5, 0.25, -0.25]));
    }

    #[test]
    fn what_isnt_a_wav_it_can_play_says_why() {
        assert_eq!(decode(b"not a wav file at all"), Err(WavError::NotWav));
        assert_eq!(decode(&wav(2, 1, 8000, 4, &[0], false)), Err(WavError::Unsupported { format: 2, bits: 4 }));
        assert_eq!(decode(&wav(PCM, 0, 8000, 16, &[0, 0], false)), Err(WavError::BadFormat));
        let mut no_data = wav(PCM, 1, 8000, 16, &[], false);
        no_data.truncate(no_data.len() - 8);
        assert_eq!(decode(&no_data), Err(WavError::NoData));
        // Cut off mid-sample: what's whole is kept
        let mut cut = wav(PCM, 1, 8000, 16, &[0, 0x40, 0, 0x40], false);
        cut.pop();
        assert_eq!(decode(&cut).unwrap().samples, [0.5]);
    }
}
