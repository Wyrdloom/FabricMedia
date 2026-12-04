//! One Opus stream (`opus_decoder.c`): each frame of a packet through SILK, CELT or both (hybrid: SILK below 8 kHz,
//! CELT above), with the redundant CELT frames and cross-fades that smooth a switch between modes.

use crate::OpusError;
use crate::celt::CeltDecoder;
use crate::celt::tables::WINDOW;
use crate::packet::{self, Bandwidth, Mode};
use crate::range::RangeDecoder;
use crate::silk::{DecodeControl, SilkDecoder};

const F20: usize = 960;
const F5: usize = 240;
const F2_5: usize = 120;

/// Decodes one Opus stream of one or two channels to 48 kHz.
#[derive(Clone, Debug)]
pub struct Decoder {
    channels: usize,
    celt: CeltDecoder,
    silk: SilkDecoder,
    stream_channels: usize,
    bandwidth: Bandwidth,
    mode: Mode,
    prev_mode: Option<Mode>,
    frame_size: usize,
    prev_redundancy: bool,
    range_final: u32,
}

/// `out = w * in2 + (1 - w) * in1` over `overlap` samples per channel, w the window squared.
fn smooth_fade(in1: &[f32], in2: &[f32], out: &mut [f32], overlap: usize, channels: usize) {
    for c in 0..channels {
        for (i, &wi) in WINDOW.iter().enumerate().take(overlap) {
            let w = wi * wi;
            let k = i * channels + c;
            if let (Some(&a), Some(&b)) = (in1.get(k), in2.get(k))
                && let Some(o) = out.get_mut(k)
            {
                *o = w * b + (1.0 - w) * a;
            }
        }
    }
}

impl Decoder {
    /// A decoder for `channels` (1 or 2) output channels. A stereo decoder plays mono packets on both channels, and
    /// a mono one mixes stereo packets down.
    pub fn new(channels: usize) -> Result<Decoder, OpusError> {
        if !(1..=2).contains(&channels) {
            return Err(OpusError::BadChannels);
        }
        Ok(Decoder {
            channels,
            celt: CeltDecoder::new(channels),
            silk: SilkDecoder::new(),
            stream_channels: channels,
            bandwidth: Bandwidth::Full,
            mode: Mode::Celt,
            prev_mode: None,
            frame_size: F2_5,
            prev_redundancy: false,
            range_final: 0,
        })
    }

    /// Output channels.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Forgets everything from earlier packets.
    pub fn reset(&mut self) {
        self.celt.reset();
        self.silk.reset();
        self.stream_channels = self.channels;
        self.prev_mode = None;
        self.frame_size = F2_5;
        self.prev_redundancy = false;
        self.range_final = 0;
    }

    /// The final state of the range decoder after the last packet, which an encoder's matches when the packet was
    /// decoded as it was made.
    pub fn final_range(&self) -> u32 {
        self.range_final
    }

    /// Decodes a packet to interleaved samples at 48 kHz (as many per channel as the packet holds). An empty packet
    /// conceals a lost one, as `conceal` does, with the last packet's length.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>, OpusError> {
        if packet.is_empty() {
            return self.conceal(self.frame_size);
        }
        Ok(self.decode_packet(packet, false)?.0)
    }

    /// Makes up `samples` samples per channel (at 48 kHz) for a lost packet, continuing what came before.
    pub fn conceal(&mut self, samples: usize) -> Result<Vec<f32>, OpusError> {
        let samples = samples.clamp(F2_5, 5760);
        let mut out = Vec::with_capacity(samples * self.channels);
        let mut done = 0;
        while done < samples {
            let n = (samples - done).clamp(F2_5, F20);
            let pcm = self.decode_frame(None, n)?;
            done += pcm.len() / self.channels;
            out.extend(pcm);
        }
        out.truncate(samples * self.channels);
        Ok(out)
    }

    /// Decodes one packet (self-delimited in a multistream packet), returning its samples and the bytes it took.
    pub(crate) fn decode_packet(&mut self, data: &[u8], self_delimited: bool) -> Result<(Vec<f32>, usize), OpusError> {
        let p = packet::parse(data, self_delimited)?;
        self.mode = p.toc.mode;
        self.bandwidth = p.toc.bandwidth;
        self.frame_size = p.toc.frame_size;
        self.stream_channels = if p.toc.stereo { 2 } else { 1 };
        let mut out = Vec::with_capacity(p.frames.len() * self.frame_size * self.channels);
        for f in &p.frames {
            let pcm = self.decode_frame(Some(&data[f.clone()]), self.frame_size)?;
            out.extend(pcm);
        }
        Ok((out, p.len))
    }

    /// One frame (`opus_decode_frame`): `None` (or a frame of one byte or less) conceals.
    fn decode_frame(&mut self, data: Option<&[u8]>, frame_size: usize) -> Result<Vec<f32>, OpusError> {
        let ch = self.channels;
        if frame_size < F2_5 {
            return Err(OpusError::InvalidPacket);
        }
        let data = data.filter(|d| d.len() > 1);
        let mut frame_size = frame_size;
        if data.is_none() {
            frame_size = frame_size.min(self.frame_size);
        }
        let mut len = data.map_or(0, <[u8]>::len);
        let (audiosize, mode) = match data {
            Some(_) => (self.frame_size, self.mode),
            None => match self.prev_mode {
                None => return Ok(vec![0.0; frame_size * ch]),
                Some(m) => (frame_size, m),
            },
        };
        let mut dec = RangeDecoder::new(data.unwrap_or(&[]));
        if data.is_none() && frame_size > F20 && mode != Mode::Silk {
            let mut out = Vec::new();
            let mut n = 0;
            while n < frame_size {
                let pcm = self.decode_frame(None, F20)?;
                out.extend(pcm);
                n += F20;
            }
            return Ok(out);
        }
        let mut transition = false;
        let mut pcm_transition: Vec<f32> = Vec::new();
        if data.is_some()
            && let Some(prev) = self.prev_mode
            && ((mode == Mode::Celt && prev != Mode::Celt && !self.prev_redundancy) || (mode != Mode::Celt && prev == Mode::Celt))
        {
            transition = true;
            if mode == Mode::Celt {
                pcm_transition = self.decode_frame(None, F5.min(audiosize))?;
            }
        }
        if audiosize > frame_size {
            return Err(OpusError::InvalidPacket);
        }
        let frame_size = audiosize;

        // SILK
        let mut pcm_silk: Vec<i16> = Vec::new();
        if mode != Mode::Celt {
            if self.prev_mode == Some(Mode::Celt) {
                self.silk.reset();
            }
            let internal_rate = if mode == Mode::Silk {
                match self.bandwidth {
                    Bandwidth::Narrow => 8000,
                    Bandwidth::Medium => 12000,
                    _ => 16000,
                }
            } else {
                16000
            };
            let ctl = DecodeControl {
                channels_api: ch,
                channels_internal: self.stream_channels,
                payload_ms: (1000 * audiosize / 48000).max(10),
                internal_rate,
            };
            let lost = data.is_none();
            let mut decoded = 0;
            while decoded < frame_size {
                match self.silk.decode(&ctl, lost, decoded == 0, &mut dec, &mut pcm_silk) {
                    Ok(n) if n > 0 => decoded += n,
                    _ if lost => {
                        pcm_silk.resize(pcm_silk.len() + (frame_size - decoded) * ch, 0);
                        decoded = frame_size;
                    }
                    _ => return Err(OpusError::InvalidPacket),
                }
            }
        }

        let mut redundancy = false;
        let mut celt_to_silk = false;
        let mut redundancy_bytes = 0usize;
        if data.is_some()
            && mode != Mode::Celt
            && dec.tell() + 17 + 20 * i32::from(mode == Mode::Hybrid) <= 8 * len as i32
        {
            redundancy = if mode == Mode::Hybrid { dec.bit_logp(12) } else { true };
            if redundancy {
                celt_to_silk = dec.bit_logp(1);
                let rb = if mode == Mode::Hybrid { dec.uint(256) as isize + 2 } else { len as isize - ((dec.tell() as isize + 7) >> 3) };
                let new_len = len as isize - rb;
                if new_len * 8 < dec.tell() as isize || rb < 0 {
                    len = 0;
                    redundancy_bytes = 0;
                    redundancy = false;
                } else {
                    len = new_len as usize;
                    redundancy_bytes = rb as usize;
                }
                dec.storage = dec.storage.saturating_sub(redundancy_bytes as u32);
            }
        }
        let start_band = if mode != Mode::Celt { 17 } else { 0 };
        self.celt.end = match self.bandwidth {
            Bandwidth::Narrow => 13,
            Bandwidth::Medium | Bandwidth::Wide => 17,
            Bandwidth::SuperWide => 19,
            Bandwidth::Full => 21,
        };
        self.celt.stream_channels = self.stream_channels;
        if redundancy {
            transition = false;
        }
        if transition && mode != Mode::Celt {
            pcm_transition = self.decode_frame(None, F5.min(audiosize))?;
        }
        let redundant_frame = data.and_then(|d| d.get(len..len + redundancy_bytes));
        let mut redundant_audio = vec![0.0f32; F5 * ch];
        let mut redundant_rng = 0;
        if redundancy && celt_to_silk {
            self.celt.start = 0;
            // (a damaged redundant frame only spoils the cross-fade; the frame itself still decodes)
            let _ = self.celt.decode(redundant_frame, &mut redundant_audio, F5, None);
            redundant_rng = self.celt.rng;
        }
        self.celt.start = start_band;
        let mut pcm = vec![0.0f32; frame_size * ch];
        let mut celt_failed = false;
        if mode != Mode::Silk {
            let celt_frame_size = F20.min(frame_size);
            if Some(mode) != self.prev_mode && self.prev_mode.is_some() && !self.prev_redundancy {
                self.celt.reset();
            }
            let celt_data = data.map(|d| &d[..len.min(d.len())]);
            let dec_ref = if data.is_some() { Some(&mut dec) } else { None };
            if self.celt.decode(celt_data, &mut pcm, celt_frame_size, dec_ref).is_err() {
                celt_failed = true;
            }
        } else if self.prev_mode == Some(Mode::Hybrid) && !(redundancy && celt_to_silk && self.prev_redundancy) {
            // A hybrid to SILK switch: let the MDCT fade out by decoding a silent frame
            self.celt.start = 0;
            let mut fade = vec![0.0f32; F2_5 * ch];
            let _ = self.celt.decode(Some(&[0xFF, 0xFF]), &mut fade, F2_5, None);
            pcm[..F2_5 * ch].copy_from_slice(&fade);
        }
        if mode != Mode::Celt {
            for (o, &s) in pcm.iter_mut().zip(&pcm_silk) {
                *o += (1.0 / 32768.0) * f32::from(s);
            }
        }
        if redundancy && !celt_to_silk {
            self.celt.reset();
            self.celt.start = 0;
            let _ = self.celt.decode(redundant_frame, &mut redundant_audio, F5, None);
            redundant_rng = self.celt.rng;
            let at = ch * (frame_size - F2_5);
            let tail: Vec<f32> = pcm[at..].to_vec();
            smooth_fade(&tail, &redundant_audio[ch * F2_5..], &mut pcm[at..], F2_5, ch);
        }
        if redundancy && celt_to_silk {
            pcm[..F2_5 * ch].copy_from_slice(&redundant_audio[..F2_5 * ch]);
            let rest: Vec<f32> = pcm[ch * F2_5..].to_vec();
            smooth_fade(&redundant_audio[ch * F2_5..], &rest, &mut pcm[ch * F2_5..], F2_5, ch);
        }
        if transition {
            if audiosize >= F5 {
                pcm[..ch * F2_5].copy_from_slice(&pcm_transition[..ch * F2_5]);
                let rest: Vec<f32> = pcm[ch * F2_5..].to_vec();
                smooth_fade(&pcm_transition[ch * F2_5..], &rest, &mut pcm[ch * F2_5..], F2_5, ch);
            } else {
                let cur = pcm.clone();
                smooth_fade(&pcm_transition, &cur, &mut pcm, F2_5, ch);
            }
        }
        self.range_final = if len <= 1 { 0 } else { dec.final_range() ^ redundant_rng };
        self.prev_mode = Some(mode);
        self.prev_redundancy = redundancy && !celt_to_silk;
        if celt_failed {
            return Err(OpusError::InvalidPacket);
        }
        Ok(pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_or_two_channels() {
        assert!(Decoder::new(0).is_err());
        assert!(Decoder::new(3).is_err());
        assert_eq!(Decoder::new(2).unwrap().channels(), 2);
    }

    #[test]
    fn a_lost_packet_before_any_is_silence() {
        let mut d = Decoder::new(2).unwrap();
        let pcm = d.conceal(960).unwrap();
        assert_eq!(pcm.len(), 1920);
        assert!(pcm.iter().all(|&v| v == 0.0));
    }

    #[test]
    fn every_config_decodes_random_frames_without_panicking() {
        let mut seed = 2024u32;
        let mut next = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (seed >> 16) as u8
        };
        for channels in 1..=2 {
            let mut d = Decoder::new(channels).unwrap();
            for config in 0..32u8 {
                for code in 0..4u8 {
                    let stereo = next() & 4;
                    let len = 1 + (next() as usize) % 200;
                    let mut p = vec![(config << 3) | stereo | code];
                    p.extend((0..len).map(|_| next()));
                    match d.decode(&p) {
                        Ok(pcm) => {
                            let toc = packet::Toc::parse(p[0]);
                            assert_eq!(pcm.len() % (toc.frame_size * channels), 0);
                            assert!(pcm.iter().all(|v| v.is_finite()), "config {config}");
                        }
                        Err(e) => assert_eq!(e, OpusError::InvalidPacket),
                    }
                    if next() & 7 == 0 {
                        assert!(d.conceal(480).unwrap().iter().all(|v| v.is_finite()));
                    }
                }
            }
        }
    }
}
