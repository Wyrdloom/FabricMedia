//! One Opus stream (`opus_decoder.c`): each frame of a packet through SILK, CELT or both (hybrid: SILK below 8 kHz,
//! CELT above), with the redundant CELT frames and cross-fades that smooth a switch between modes, at 8, 12, 16, 24 or
//! 48 kHz, and a lost packet's frames decoded from the forward error correction (LBRR) data in the packet after it.

use crate::OpusError;
use crate::celt::CeltDecoder;
use crate::celt::tables::WINDOW;
use crate::packet::{self, Bandwidth, Mode};
use crate::range::RangeDecoder;
use crate::silk::{DecodeControl, Lost, SilkDecoder};

/// The rates Opus decodes to.
pub const RATES: [u32; 5] = [8000, 12000, 16000, 24000, 48000];

/// Decodes one Opus stream of one or two channels, at 48 kHz or one of the other [`RATES`].
#[derive(Clone, Debug)]
pub struct Decoder {
    channels: usize,
    rate: u32,
    /// 20, 5 and 2.5 ms, in samples at `rate`.
    f20: usize,
    f5: usize,
    f2_5: usize,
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

/// `out = w * in2 + (1 - w) * in1` over `overlap` samples per channel, w the window squared (the 48 kHz window, every
/// `step`th value of it at a lower rate).
fn smooth_fade(in1: &[f32], in2: &[f32], out: &mut [f32], overlap: usize, channels: usize, step: usize) {
    for c in 0..channels {
        for (i, &wi) in WINDOW.iter().step_by(step.max(1)).enumerate().take(overlap) {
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
    /// A decoder for `channels` (1 or 2) output channels at 48 kHz. A stereo decoder plays mono packets on both
    /// channels, and a mono one mixes stereo packets down.
    pub fn new(channels: usize) -> Result<Decoder, OpusError> {
        Decoder::with_rate(channels, 48000)
    }

    /// A decoder for `channels` (1 or 2) output channels at `rate`: 8000, 12000, 16000, 24000 or 48000, as libopus
    /// decodes to (SILK resampled to it, CELT's bands above it left out and its samples taken at that rate).
    pub fn with_rate(channels: usize, rate: u32) -> Result<Decoder, OpusError> {
        if !(1..=2).contains(&channels) {
            return Err(OpusError::BadChannels);
        }
        if !RATES.contains(&rate) {
            return Err(OpusError::BadRate);
        }
        let f5 = rate as usize / 200;
        Ok(Decoder {
            channels,
            rate,
            f20: rate as usize / 50,
            f5,
            f2_5: f5 / 2,
            celt: CeltDecoder::with_downsample(channels, (48000 / rate) as usize),
            silk: SilkDecoder::new(),
            stream_channels: channels,
            bandwidth: Bandwidth::Full,
            mode: Mode::Celt,
            prev_mode: None,
            frame_size: f5 / 2,
            prev_redundancy: false,
            range_final: 0,
        })
    }

    /// Output channels.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// The rate decoded to.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// A packet's frame size (given at 48 kHz) at this decoder's rate.
    fn at_rate(&self, samples_48k: usize) -> usize {
        samples_48k * self.rate as usize / 48000
    }

    /// Forgets everything from earlier packets.
    pub fn reset(&mut self) {
        self.celt.reset();
        self.silk.reset();
        self.stream_channels = self.channels;
        self.prev_mode = None;
        self.frame_size = self.f2_5;
        self.prev_redundancy = false;
        self.range_final = 0;
    }

    /// The final state of the range decoder after the last packet, which an encoder's matches when the packet was
    /// decoded as it was made.
    pub fn final_range(&self) -> u32 {
        self.range_final
    }

    /// Decodes a packet to interleaved samples at the decoder's rate (as many per channel as the packet holds). An
    /// empty packet conceals a lost one, as `conceal` does, with the last packet's length.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>, OpusError> {
        if packet.is_empty() {
            return self.conceal(self.frame_size);
        }
        Ok(self.decode_packet(packet, false)?.0)
    }

    /// Makes up `samples` samples per channel (at the decoder's rate) for a lost packet, continuing what came before.
    pub fn conceal(&mut self, samples: usize) -> Result<Vec<f32>, OpusError> {
        let samples = samples.clamp(self.f2_5, 6 * self.f20);
        let mut out = Vec::with_capacity(samples * self.channels);
        let mut done = 0;
        while done < samples {
            let n = (samples - done).clamp(self.f2_5, self.f20);
            let pcm = self.decode_frame(None, n, false)?;
            done += pcm.len() / self.channels;
            out.extend(pcm);
        }
        out.truncate(samples * self.channels);
        Ok(out)
    }

    /// Decodes `samples` samples per channel (at the decoder's rate: the lost packet's length) in place of a lost
    /// packet, from the forward error correction (LBRR) data in `packet`, the packet after it, which is then decoded
    /// as usual with `decode`. That data copies the lost packet's last frame (at a lower quality), in SILK and hybrid
    /// packets whose encoder was told to expect loss; the rest of the lost packet, and all of it where `packet` has no
    /// copy (CELT, or no LBRR data), is concealed as `conceal` does. A hybrid packet's copy has SILK's band only, so
    /// CELT's bands above it are concealed.
    pub fn decode_fec(&mut self, packet: &[u8], samples: usize) -> Result<Vec<f32>, OpusError> {
        if packet.is_empty() {
            return self.conceal(samples);
        }
        Ok(self.decode_fec_packet(packet, false, samples)?.0)
    }

    /// `decode_fec` of one packet (self-delimited in a multistream packet), returning its samples and the bytes the
    /// packet took (`opus_decode_native` with `decode_fec`).
    pub(crate) fn decode_fec_packet(&mut self, data: &[u8], self_delimited: bool, samples: usize) -> Result<(Vec<f32>, usize), OpusError> {
        let p = packet::parse(data, self_delimited)?;
        let frame_size = self.at_rate(p.toc.frame_size);
        if samples < frame_size || p.toc.mode == Mode::Celt || self.prev_mode == Some(Mode::Celt) {
            return Ok((self.conceal(samples)?, p.len));
        }
        let mut out = Vec::with_capacity(samples * self.channels);
        if samples > frame_size {
            out.extend(self.conceal(samples - frame_size)?);
        }
        self.mode = p.toc.mode;
        self.bandwidth = p.toc.bandwidth;
        self.frame_size = frame_size;
        self.stream_channels = if p.toc.stereo { 2 } else { 1 };
        let first = p.frames.first().ok_or(OpusError::InvalidPacket)?;
        out.extend(self.decode_frame(Some(&data[first.clone()]), frame_size, true)?);
        Ok((out, p.len))
    }

    /// Decodes one packet (self-delimited in a multistream packet), returning its samples and the bytes it took.
    pub(crate) fn decode_packet(&mut self, data: &[u8], self_delimited: bool) -> Result<(Vec<f32>, usize), OpusError> {
        let p = packet::parse(data, self_delimited)?;
        self.mode = p.toc.mode;
        self.bandwidth = p.toc.bandwidth;
        self.frame_size = self.at_rate(p.toc.frame_size);
        self.stream_channels = if p.toc.stereo { 2 } else { 1 };
        let mut out = Vec::with_capacity(p.frames.len() * self.frame_size * self.channels);
        for f in &p.frames {
            let pcm = self.decode_frame(Some(&data[f.clone()]), self.frame_size, false)?;
            out.extend(pcm);
        }
        Ok((out, p.len))
    }

    /// One frame (`opus_decode_frame`): `None` (or a frame of one byte or less) conceals; `fec` decodes the LBRR data
    /// of `data` in place of the frame before it.
    fn decode_frame(&mut self, data: Option<&[u8]>, frame_size: usize, fec: bool) -> Result<Vec<f32>, OpusError> {
        let ch = self.channels;
        let (f20, f5, f2_5) = (self.f20, self.f5, self.f2_5);
        let step = (48000 / self.rate) as usize;
        if frame_size < f2_5 {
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
        if data.is_none() && frame_size > f20 && mode != Mode::Silk {
            let mut out = Vec::new();
            let mut n = 0;
            while n < frame_size {
                let pcm = self.decode_frame(None, f20, false)?;
                out.extend(pcm);
                n += f20;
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
                pcm_transition = self.decode_frame(None, f5.min(audiosize), false)?;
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
                payload_ms: (1000 * audiosize / self.rate as usize).max(10),
                internal_rate,
                api_rate: self.rate as i32,
            };
            let lost = match (data, fec) {
                (None, _) => Lost::Packet,
                (Some(_), true) => Lost::Fec,
                (Some(_), false) => Lost::No,
            };
            let mut decoded = 0;
            while decoded < frame_size {
                match self.silk.decode(&ctl, lost, decoded == 0, &mut dec, &mut pcm_silk) {
                    Ok(n) if n > 0 => decoded += n,
                    // (Concealment, or a copy for a lost packet, failing isn't fatal)
                    _ if lost != Lost::No => {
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
            && !fec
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
            pcm_transition = self.decode_frame(None, f5.min(audiosize), false)?;
        }
        let redundant_frame = data.and_then(|d| d.get(len..len + redundancy_bytes));
        let mut redundant_audio = vec![0.0f32; f5 * ch];
        let mut redundant_rng = 0;
        if redundancy && celt_to_silk {
            self.celt.start = 0;
            // (a damaged redundant frame only spoils the cross-fade; the frame itself still decodes)
            let _ = self.celt.decode(redundant_frame, &mut redundant_audio, f5, None);
            redundant_rng = self.celt.rng;
        }
        self.celt.start = start_band;
        let mut pcm = vec![0.0f32; frame_size * ch];
        let mut celt_failed = false;
        if mode != Mode::Silk {
            let celt_frame_size = f20.min(frame_size);
            if Some(mode) != self.prev_mode && self.prev_mode.is_some() && !self.prev_redundancy {
                self.celt.reset();
            }
            // (A copy for a lost packet has SILK's band only: CELT's is concealed)
            let celt_data = data.filter(|_| !fec).map(|d| &d[..len.min(d.len())]);
            let dec_ref = if celt_data.is_some() { Some(&mut dec) } else { None };
            if self.celt.decode(celt_data, &mut pcm, celt_frame_size, dec_ref).is_err() {
                celt_failed = true;
            }
        } else if self.prev_mode == Some(Mode::Hybrid) && !(redundancy && celt_to_silk && self.prev_redundancy) {
            // A hybrid to SILK switch: let the MDCT fade out by decoding a silent frame
            self.celt.start = 0;
            let mut fade = vec![0.0f32; f2_5 * ch];
            let _ = self.celt.decode(Some(&[0xFF, 0xFF]), &mut fade, f2_5, None);
            pcm[..f2_5 * ch].copy_from_slice(&fade);
        }
        if mode != Mode::Celt {
            for (o, &s) in pcm.iter_mut().zip(&pcm_silk) {
                *o += (1.0 / 32768.0) * f32::from(s);
            }
        }
        if redundancy && !celt_to_silk {
            self.celt.reset();
            self.celt.start = 0;
            let _ = self.celt.decode(redundant_frame, &mut redundant_audio, f5, None);
            redundant_rng = self.celt.rng;
            let at = ch * (frame_size - f2_5);
            let tail: Vec<f32> = pcm[at..].to_vec();
            smooth_fade(&tail, &redundant_audio[ch * f2_5..], &mut pcm[at..], f2_5, ch, step);
        }
        if redundancy && celt_to_silk {
            pcm[..f2_5 * ch].copy_from_slice(&redundant_audio[..f2_5 * ch]);
            let rest: Vec<f32> = pcm[ch * f2_5..].to_vec();
            smooth_fade(&redundant_audio[ch * f2_5..], &rest, &mut pcm[ch * f2_5..], f2_5, ch, step);
        }
        if transition {
            if audiosize >= f5 {
                pcm[..ch * f2_5].copy_from_slice(&pcm_transition[..ch * f2_5]);
                let rest: Vec<f32> = pcm[ch * f2_5..].to_vec();
                smooth_fade(&pcm_transition[ch * f2_5..], &rest, &mut pcm[ch * f2_5..], f2_5, ch, step);
            } else {
                let cur = pcm.clone();
                smooth_fade(&pcm_transition, &cur, &mut pcm, f2_5, ch, step);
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
    fn every_rate_gives_its_share_of_a_packet_and_others_are_refused() {
        for rate in RATES {
            for channels in 1..=2 {
                let mut d = Decoder::with_rate(channels, rate).unwrap();
                assert_eq!(d.rate(), rate);
                // CELT 20 ms silence, then 2.5 ms, then a lost packet as long as the last
                assert_eq!(d.decode(&[0xF8, 0xFF, 0xFF]).unwrap().len(), rate as usize / 50 * channels, "{rate}");
                assert_eq!(d.decode(&[0xE0, 0xFF, 0xFF]).unwrap().len(), rate as usize / 400 * channels, "{rate}");
                assert_eq!(d.decode(&[]).unwrap().len(), rate as usize / 400 * channels, "{rate}");
            }
        }
        assert_eq!(Decoder::with_rate(1, 44100).err(), Some(OpusError::BadRate));
    }

    #[test]
    fn fec_without_a_copy_to_decode_conceals() {
        let celt: &[u8] = &[0xF8, 0xFF, 0xFF];
        // A SILK NB 20 ms packet of zeros (its LBRR flag unset)
        let silk: &[u8] = &[0x08, 0, 0, 0, 0, 0, 0, 0];
        let mut d = Decoder::new(1).unwrap();
        d.decode(silk).unwrap();
        // From a CELT packet (which has no copies), after SILK: concealed
        let mut same = d.clone();
        assert_eq!(d.decode_fec(celt, 960).unwrap(), same.conceal(960).unwrap());
        // Shorter than the packet after it (which can't be a copy of it): concealed
        let mut same = d.clone();
        assert_eq!(d.decode_fec(silk, 480).unwrap(), same.conceal(480).unwrap());
        // Nothing after it: concealed
        let mut same = d.clone();
        assert_eq!(d.decode_fec(&[], 960).unwrap(), same.conceal(960).unwrap());
        // After CELT, whatever comes next: concealed
        d.decode(celt).unwrap();
        let mut same = d.clone();
        assert_eq!(d.decode_fec(silk, 960).unwrap(), same.conceal(960).unwrap());
        // Longer than the packet after: the rest concealed first, as long as asked for
        let mut d = Decoder::new(1).unwrap();
        d.decode(silk).unwrap();
        assert_eq!(d.decode_fec(silk, 1920).unwrap().len(), 1920);
        // A damaged packet is refused
        assert_eq!(d.decode_fec(&[0x0B, 0], 960), Err(OpusError::InvalidPacket));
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
