//! Several Opus streams in one packet (`opus_multistream.c`, RFC 7845 section 5.1.1), as Ogg Opus carries surround:
//! each stream but the last is self-delimited, coupled (stereo) streams come first, and the header's mapping table
//! says which decoded channel each output channel plays.

use crate::decoder::Decoder;
use crate::head::OpusHead;
use crate::OpusError;

/// Decodes the packets of a stream with any channel mapping (one stream for family 0, several for 1 and 255).
#[derive(Clone, Debug)]
pub struct MultistreamDecoder {
    decoders: Vec<Decoder>,
    coupled: usize,
    mapping: Vec<u8>,
}

impl MultistreamDecoder {
    /// A decoder for the streams and channels `head` describes, at 48 kHz.
    pub fn new(head: &OpusHead) -> Result<MultistreamDecoder, OpusError> {
        MultistreamDecoder::with_rate(head, 48000)
    }

    /// A decoder for the streams and channels `head` describes, at `rate` (one of [`RATES`](crate::RATES)).
    pub fn with_rate(head: &OpusHead, rate: u32) -> Result<MultistreamDecoder, OpusError> {
        let streams = usize::from(head.stream_count);
        let coupled = usize::from(head.coupled_count);
        if streams == 0 || coupled > streams || head.mapping.len() != usize::from(head.channels) || head.channels == 0 {
            return Err(OpusError::BadHeader("its stream counts don't add up"));
        }
        let decoders = (0..streams).map(|s| Decoder::with_rate(if s < coupled { 2 } else { 1 }, rate)).collect::<Result<Vec<_>, _>>()?;
        Ok(MultistreamDecoder { decoders, coupled, mapping: head.mapping.clone() })
    }

    /// Output channels.
    pub fn channels(&self) -> usize {
        self.mapping.len()
    }

    /// Forgets everything from earlier packets.
    pub fn reset(&mut self) {
        self.decoders.iter_mut().for_each(Decoder::reset);
    }

    /// Decodes a packet to interleaved samples at the decoder's rate, in the stream's channel order.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>, OpusError> {
        self.decode_any(packet, None)
    }

    /// Decodes `samples` samples per channel in place of a lost packet from the forward error correction data in
    /// `packet`, the packet after it, as [`Decoder::decode_fec`] does for each stream.
    pub fn decode_fec(&mut self, packet: &[u8], samples: usize) -> Result<Vec<f32>, OpusError> {
        self.decode_any(packet, Some(samples))
    }

    /// A packet decoded, or with `fec`, so many samples from its forward error correction data.
    fn decode_any(&mut self, packet: &[u8], fec: Option<usize>) -> Result<Vec<f32>, OpusError> {
        if packet.is_empty() {
            let mut outs = Vec::new();
            for d in self.decoders.iter_mut() {
                outs.push(match fec {
                    Some(samples) => d.conceal(samples)?,
                    None => d.decode(&[])?,
                });
            }
            return Ok(self.interleave(&outs));
        }
        let streams = self.decoders.len();
        if packet.len() < 2 * streams - 1 {
            return Err(OpusError::InvalidPacket);
        }
        let mut outs = Vec::with_capacity(streams);
        let mut at = 0;
        let mut frames = None;
        for (s, d) in self.decoders.iter_mut().enumerate() {
            let rest = packet.get(at..).filter(|r| !r.is_empty()).ok_or(OpusError::InvalidPacket)?;
            let (pcm, used) = match fec {
                Some(samples) => d.decode_fec_packet(rest, s + 1 != streams, samples)?,
                None => d.decode_packet(rest, s + 1 != streams)?,
            };
            let n = pcm.len() / d.channels();
            if *frames.get_or_insert(n) != n {
                return Err(OpusError::InvalidPacket);
            }
            at += used;
            outs.push(pcm);
        }
        Ok(self.interleave(&outs))
    }

    fn interleave(&self, outs: &[Vec<f32>]) -> Vec<f32> {
        let channels = self.mapping.len();
        let frames = outs.first().map_or(0, |o| o.len() / if self.coupled > 0 { 2 } else { 1 });
        let mut pcm = vec![0.0f32; frames * channels];
        for (c, &m) in self.mapping.iter().enumerate() {
            if m == 255 {
                continue;
            }
            let m = usize::from(m);
            // Coupled streams give channels 2s and 2s+1, then each mono stream one
            let (stream, which, width) = if m < 2 * self.coupled { (m / 2, m % 2, 2) } else { (m - self.coupled, 0, 1) };
            let Some(src) = outs.get(stream) else { continue };
            for i in 0..frames {
                pcm[i * channels + c] = src.get(i * width + which).copied().unwrap_or(0.0);
            }
        }
        pcm
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(channels: u8, streams: u8, coupled: u8, mapping: &[u8]) -> OpusHead {
        OpusHead {
            version: 1,
            channels,
            pre_skip: 0,
            input_rate: 48000,
            output_gain: 0,
            mapping_family: 1,
            stream_count: streams,
            coupled_count: coupled,
            mapping: mapping.to_vec(),
        }
    }

    #[test]
    fn silent_frames_of_every_stream_make_silent_channels() {
        let mut d = MultistreamDecoder::new(&head(6, 4, 2, &[0, 4, 1, 2, 3, 5])).unwrap();
        // CELT FB 20 ms stereo (0xFC) silence frames for the coupled streams, mono (0xF8) for the rest: each
        // self-delimited but the last
        let mut p = Vec::new();
        for _ in 0..2 {
            p.extend([0xFC, 2, 0xFF, 0xFF]);
        }
        p.extend([0xF8, 2, 0xFF, 0xFF]);
        p.extend([0xF8, 0xFF, 0xFF]);
        let pcm = d.decode(&p).unwrap();
        assert_eq!(pcm.len(), 960 * 6);
        assert!(pcm.iter().all(|v| v.abs() < 1e-6));
    }

    #[test]
    fn short_and_mismatched_packets_are_refused() {
        let mut d = MultistreamDecoder::new(&head(3, 2, 1, &[0, 1, 2])).unwrap();
        assert_eq!(d.decode(&[0xFC, 2]), Err(OpusError::InvalidPacket));
        // the first stream is 20 ms, the second 10 ms
        let p = [0xFC, 2, 0xFF, 0xFF, 0xF0, 0xFF, 0xFF];
        assert_eq!(d.decode(&p), Err(OpusError::InvalidPacket));
        assert!(d.decode(&[]).is_ok());
    }

    #[test]
    fn muted_channels_are_silent_and_mapping_picks_channels() {
        let d = MultistreamDecoder::new(&head(3, 1, 1, &[1, 255, 0])).unwrap();
        let pcm = d.interleave(&[vec![0.25, 0.5, 0.75, 1.0]]);
        assert_eq!(pcm, vec![0.5, 0.0, 0.25, 1.0, 0.0, 0.75]);
    }
}
