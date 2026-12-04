//! The `OpusHead` identification header that starts an Ogg Opus stream (RFC 7845 section 5.1), also what Matroska
//! and WebM carry as Opus's codec private data.

use crate::OpusError;

/// What an `OpusHead` packet says about a stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpusHead {
    /// The header's version (1; anything below 16 can be read).
    pub version: u8,
    /// Output channels.
    pub channels: u8,
    /// Samples (at 48 kHz) to drop from the start of the decoded audio.
    pub pre_skip: u16,
    /// The rate the audio was made at, for information only (Opus always decodes at 48 kHz here).
    pub input_rate: u32,
    /// A gain to apply to the output, in 1/256 dB.
    pub output_gain: i16,
    /// How channels are made from streams: 0 (mono or stereo, one stream), 1 (Vorbis channel order, up to 8), or 255
    /// (unspecified).
    pub mapping_family: u8,
    /// Streams in each packet.
    pub stream_count: u8,
    /// How many of those streams are stereo (they come first).
    pub coupled_count: u8,
    /// For each output channel, the decoded channel it comes from (coupled streams give two each, then the mono
    /// ones), or 255 for silence.
    pub mapping: Vec<u8>,
}

impl OpusHead {
    /// Reads an `OpusHead` packet.
    pub fn parse(data: &[u8]) -> Result<OpusHead, OpusError> {
        if !data.starts_with(b"OpusHead") {
            return Err(OpusError::NotOpus);
        }
        if data.len() < 19 {
            return Err(OpusError::BadHeader("it ends early"));
        }
        let version = data[8];
        if version >> 4 != 0 {
            return Err(OpusError::BadHeader("its version isn't one this reads"));
        }
        let channels = data[9];
        if channels == 0 {
            return Err(OpusError::BadHeader("it has no channels"));
        }
        let pre_skip = u16::from_le_bytes([data[10], data[11]]);
        let input_rate = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
        let output_gain = i16::from_le_bytes([data[16], data[17]]);
        let mapping_family = data[18];
        let (stream_count, coupled_count, mapping) = if mapping_family == 0 {
            if channels > 2 {
                return Err(OpusError::BadHeader("mapping family 0 has at most two channels"));
            }
            (1, channels - 1, (0..channels).collect())
        } else {
            let Some(table) = data.get(21..21 + usize::from(channels)) else { return Err(OpusError::BadHeader("it ends early")) };
            let streams = data[19];
            let coupled = data[20];
            if streams == 0 || coupled > streams || usize::from(streams) + usize::from(coupled) > 255 {
                return Err(OpusError::BadHeader("its stream counts don't add up"));
            }
            if mapping_family == 1 && channels > 8 {
                return Err(OpusError::BadHeader("mapping family 1 has at most eight channels"));
            }
            let decoded = u16::from(streams) + u16::from(coupled);
            if table.iter().any(|&m| m != 255 && u16::from(m) >= decoded) {
                return Err(OpusError::BadHeader("its channel mapping names a channel no stream has"));
            }
            (streams, coupled, table.to_vec())
        };
        Ok(OpusHead { version, channels, pre_skip, input_rate, output_gain, mapping_family, stream_count, coupled_count, mapping })
    }

    /// The output gain as a factor (10^(gain / 20 dB)).
    pub fn gain(&self) -> f32 {
        10f64.powf(f64::from(self.output_gain) / (20.0 * 256.0)) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(channels: u8, family: u8, rest: &[u8]) -> Vec<u8> {
        let mut d = b"OpusHead".to_vec();
        d.extend([1, channels, 0x38, 0x01, 0x80, 0xBB, 0, 0, 0x00, 0x01, family]);
        d.extend(rest);
        d
    }

    #[test]
    fn family_0_is_one_stream() {
        let h = OpusHead::parse(&head(2, 0, &[])).unwrap();
        assert_eq!((h.channels, h.pre_skip, h.input_rate, h.output_gain), (2, 312, 48000, 256));
        assert_eq!((h.stream_count, h.coupled_count, h.mapping.clone()), (1, 1, vec![0, 1]));
        assert!((h.gain() - 10f32.powf(1.0 / 20.0)).abs() < 1e-6);
        let h = OpusHead::parse(&head(1, 0, &[])).unwrap();
        assert_eq!((h.stream_count, h.coupled_count), (1, 0));
    }

    #[test]
    fn family_1_reads_its_table() {
        // 5.1: 4 streams, 2 coupled, Vorbis order
        let h = OpusHead::parse(&head(6, 1, &[4, 2, 0, 4, 1, 2, 3, 5])).unwrap();
        assert_eq!((h.stream_count, h.coupled_count), (4, 2));
        assert_eq!(h.mapping, vec![0, 4, 1, 2, 3, 5]);
    }

    #[test]
    fn bad_headers_are_refused() {
        assert_eq!(OpusHead::parse(b"OpusTags"), Err(OpusError::NotOpus));
        assert!(matches!(OpusHead::parse(&head(2, 0, &[])[..15]), Err(OpusError::BadHeader(_))));
        assert!(matches!(OpusHead::parse(&head(0, 0, &[])), Err(OpusError::BadHeader(_))));
        assert!(matches!(OpusHead::parse(&head(3, 0, &[])), Err(OpusError::BadHeader(_))));
        assert!(matches!(OpusHead::parse(&head(6, 1, &[4, 2, 0, 4])), Err(OpusError::BadHeader(_))));
        assert!(matches!(OpusHead::parse(&head(2, 1, &[1, 0, 0, 1])), Err(OpusError::BadHeader(_))));
        assert!(matches!(OpusHead::parse(&head(2, 1, &[1, 2, 0, 1])), Err(OpusError::BadHeader(_))));
        let mut v = head(2, 0, &[]);
        v[8] = 16;
        assert!(matches!(OpusHead::parse(&v), Err(OpusError::BadHeader(_))));
    }
}
