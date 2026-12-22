//! Opus audio decoded to samples, with no dependencies: a port to safe Rust of the decoder in RFC 6716's reference
//! implementation, with the fixes RFC 8251 makes to it. Every Opus packet decodes: SILK (speech, coded at 8, 12 or
//! 16 kHz in fixed point, then resampled), CELT (music, a floating-point MDCT codec) and hybrid (both at once), with
//! the redundant frames and cross-fades that smooth a switch between them, and every way a packet packs its frames.
//! Output is `f32`, interleaved, at 48 kHz, or at 8, 12, 16 or 24 kHz from a decoder made with
//! [`Decoder::with_rate`] (as libopus decodes to them: SILK resampled to the rate, CELT's bands above it left out).
//!
//! [`Decoder`] decodes one stream of one or two channels; [`MultistreamDecoder`] decodes the several streams of a
//! surround file, built from its [`OpusHead`]; [`decode_packets`] decodes a whole stream from its packets (out of
//! Ogg with `fabric_ogg`, or Matroska), applying the header's pre-skip and output gain and trimming the end as an Ogg
//! Opus player does. Lost packets are concealed with [`Decoder::conceal`], as the reference conceals them (concealment
//! isn't part of the standard, and libopus's has changed since, so concealed audio differs from libopus's), or decoded
//! from the forward error correction (LBRR) data in the packet after them with [`Decoder::decode_fec`], where the
//! encoder put it there (SILK and hybrid packets); [`decode_packets`] does that for a packet that can't be decoded.
//!
//! One step differs from the reference on purpose: the inverse MDCT's rotations use exact angles, as libopus has since
//! 1.1, rather than the reference's small-angle approximation, which keeps CELT within float rounding of libopus.
//!
//! The decoder is ported from the RFC 6716 reference implementation (Copyright 1994-2012 IETF Trust, Xiph.Org,
//! Skype Limited, Octasic, Jean-Marc Valin, Timothy B. Terriberry, CSIRO, Gregory Maxwell, Mark Borgerding, Erik de
//! Castro Lopo), used under its BSD licence, which is in `LICENSE-OPUS`.

mod celt;
mod decoder;
mod head;
mod multistream;
mod packet;
mod range;
mod silk;

pub use decoder::{Decoder, RATES};
pub use head::OpusHead;
pub use multistream::MultistreamDecoder;
pub use packet::{Bandwidth, Mode, Toc};

use std::fmt;

/// Why Opus audio couldn't be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpusError {
    /// The first packet isn't an `OpusHead`.
    NotOpus,
    /// The `OpusHead` can't be used: why, in words.
    BadHeader(&'static str),
    /// A decoder was asked for a number of channels it doesn't have (one stream is one or two).
    BadChannels,
    /// A decoder was asked for a rate Opus doesn't decode to (8, 12, 16, 24 or 48 kHz).
    BadRate,
    /// A packet is damaged, or isn't Opus.
    InvalidPacket,
    /// It decodes to more sound than is held at once.
    TooLong,
}

impl fmt::Display for OpusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpusError::NotOpus => write!(f, "This isn't Opus audio."),
            OpusError::BadHeader(why) => write!(f, "The Opus audio's header can't be used: {why}."),
            OpusError::BadChannels => write!(f, "An Opus stream has one or two channels."),
            OpusError::BadRate => write!(f, "Opus decodes to 8, 12, 16, 24 or 48 kHz."),
            OpusError::InvalidPacket => write!(f, "The Opus audio is damaged and can't be decoded."),
            OpusError::TooLong => write!(f, "The Opus audio is too long to decode whole."),
        }
    }
}

impl std::error::Error for OpusError {}

/// Decoded audio: interleaved samples at `sample_rate`.
#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// The most samples a whole sound decodes to (all channels: 4 GB of them, about three hours of 48 kHz stereo). A few
/// kilobytes of a crafted file can ask for far more than any computer holds, and running out ends the whole program.
const MOST_SAMPLES: usize = 1 << 30;

/// Adds `more` to the sound decoded, or says it's too long: past `most`, or more than there's memory for.
fn add(samples: &mut Vec<f32>, more: &[f32], most: usize) -> Result<(), OpusError> {
    if samples.len().saturating_add(more.len()) > most || samples.try_reserve(more.len()).is_err() {
        return Err(OpusError::TooLong);
    }
    samples.extend_from_slice(more);
    Ok(())
}

/// Decodes a stream from its packets: the `OpusHead` packet, then the audio packets (an `OpusTags` packet among them
/// is skipped). The header's pre-skip is dropped from the start and its output gain applied; `end_granule` (Ogg's
/// last granule position, which counts 48 kHz samples from the start, pre-skip included) trims the end. A packet that
/// can't be decoded is made up, as a player does, unless nothing at all decodes: from the forward error correction
/// data in the packet after it, where that has some, otherwise concealed.
pub fn decode_packets(head_packet: &[u8], packets: &[&[u8]], end_granule: Option<u64>) -> Result<Audio, OpusError> {
    decode_within(head_packet, packets, end_granule, MOST_SAMPLES)
}

fn decode_within(head_packet: &[u8], packets: &[&[u8]], end_granule: Option<u64>, most: usize) -> Result<Audio, OpusError> {
    let head = OpusHead::parse(head_packet)?;
    let mut decoder = MultistreamDecoder::new(&head)?;
    let channels = decoder.channels();
    let mut samples = Vec::new();
    let mut decoded_any = false;
    let mut first_error = None;
    let is_header = |p: &[u8]| p.starts_with(b"OpusTags") || p.starts_with(b"OpusHead");
    for (i, &p) in packets.iter().enumerate() {
        if is_header(p) {
            continue;
        }
        match decoder.decode(p) {
            Ok(pcm) => {
                decoded_any = true;
                add(&mut samples, &pcm, most)?;
            }
            Err(e) => {
                first_error.get_or_insert(e);
                // As long as the packet says it is, or 20 ms
                let frames = packet_samples(p).unwrap_or(960);
                // From the next packet's copy of it, when it has one
                let next = packets[i + 1..].iter().find(|q| !is_header(q));
                if let Some(pcm) = next.and_then(|q| decoder.decode_fec(q, frames).ok()).filter(|pcm| pcm.len() == frames * channels) {
                    add(&mut samples, &pcm, most)?;
                    continue;
                }
                // Otherwise concealed
                let mut lost = Vec::new();
                while lost.len() < frames * channels {
                    let pcm = decoder.decode(&[])?;
                    if pcm.is_empty() {
                        break;
                    }
                    lost.extend(pcm);
                }
                lost.resize(frames * channels, 0.0);
                add(&mut samples, &lost, most)?;
            }
        }
    }
    if !decoded_any && let Some(e) = first_error {
        return Err(e);
    }
    let skip = usize::from(head.pre_skip) * channels;
    samples.drain(..skip.min(samples.len()));
    if let Some(g) = end_granule {
        let keep = (g.saturating_sub(u64::from(head.pre_skip)) as usize).saturating_mul(channels);
        samples.truncate(keep);
    }
    if head.output_gain != 0 {
        let gain = head.gain();
        samples.iter_mut().for_each(|s| *s *= gain);
    }
    Ok(Audio { sample_rate: 48000, channels: u16::from(head.channels), samples })
}

/// The samples per channel a packet holds, from its TOC and frame count.
fn packet_samples(p: &[u8]) -> Option<usize> {
    let toc = Toc::parse(*p.first()?);
    let count = match p[0] & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => usize::from(*p.get(1)? & 0x3F),
    };
    Some(toc.frame_size * count).filter(|&n| n > 0 && n <= 5760)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(channels: u8, pre_skip: u16, gain: i16) -> Vec<u8> {
        let mut d = b"OpusHead".to_vec();
        d.push(1);
        d.push(channels);
        d.extend(pre_skip.to_le_bytes());
        d.extend(48000u32.to_le_bytes());
        d.extend(gain.to_le_bytes());
        d.push(0);
        d
    }

    #[test]
    fn errors_read_as_sentences() {
        for e in [OpusError::NotOpus, OpusError::BadHeader("it ends early"), OpusError::BadChannels, OpusError::BadRate, OpusError::InvalidPacket] {
            let s = e.to_string();
            assert!(s.ends_with('.') && s.starts_with(|c: char| c.is_uppercase()), "{s}");
        }
    }

    /// A sound past the most kept is an error, not all the memory there is (200 KB of two-byte packets was).
    #[test]
    fn a_sound_too_long_is_refused() {
        let packets: [&[u8]; 2] = [&[0xF8, 0xFF, 0xFF], &[0xF8, 0xFF, 0xFF]];
        assert!(decode_within(&head(1, 0, 0), &packets, None, 1920).is_ok());
        assert_eq!(decode_within(&head(1, 0, 0), &packets, None, 1919), Err(OpusError::TooLong));
    }

    #[test]
    fn pre_skip_and_end_trimming_count_48khz_samples() {
        // two CELT 20 ms silence packets: 1920 samples, less 312 of pre-skip, trimmed to a granule of 1500
        let packets: [&[u8]; 3] = [b"OpusTags....", &[0xF8, 0xFF, 0xFF], &[0xF8, 0xFF, 0xFF]];
        let a = decode_packets(&head(1, 312, 0), &packets, None).unwrap();
        assert_eq!((a.sample_rate, a.channels, a.samples.len()), (48000, 1, 1920 - 312));
        let a = decode_packets(&head(1, 312, 0), &packets, Some(1500)).unwrap();
        assert_eq!(a.samples.len(), 1500 - 312);
        let a = decode_packets(&head(2, 0, 0), &packets, Some(100)).unwrap();
        assert_eq!(a.samples.len(), 200);
    }

    #[test]
    fn damaged_packets_are_concealed_unless_nothing_decodes() {
        let good: &[u8] = &[0xF8, 0xFF, 0xFF];
        let bad: &[u8] = &[0xFB, 0x00];
        let a = decode_packets(&head(1, 0, 0), &[good, bad, good], None).unwrap();
        assert_eq!(a.samples.len(), 960 * 3);
        assert_eq!(decode_packets(&head(1, 0, 0), &[bad], None), Err(OpusError::InvalidPacket));
        assert_eq!(decode_packets(b"OpusHea", &[good], None), Err(OpusError::NotOpus));
    }

    #[test]
    fn random_packets_never_panic() {
        let mut seed = 77u32;
        let mut next = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (seed >> 16) as u8
        };
        let packets: Vec<Vec<u8>> = (0..300)
            .map(|_| {
                let len = next() as usize % 120;
                (0..len).map(|_| next()).collect()
            })
            .collect();
        let refs: Vec<&[u8]> = packets.iter().map(Vec::as_slice).collect();
        for channels in 1..=2 {
            if let Ok(a) = decode_packets(&head(channels, 100, -300), &refs, None) {
                assert!(a.samples.iter().all(|v| v.is_finite()));
            }
        }
    }
}
