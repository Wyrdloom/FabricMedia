//! AAC's setup, its AudioSpecificConfig (as MP4's `esds` and Matroska's `A_AAC` private data hold it), and ADTS, the
//! stream `.aac` files are: a header before each frame, which gives the setup.

/// What an AudioSpecificConfig says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AacConfig {
    /// The audio object type (2 is AAC-LC); for HE-AAC signalled explicitly, the type under its SBR or PS.
    pub object_type: u8,
    /// The core's rate, before any SBR doubles it.
    pub sample_rate: u32,
    /// The channel configuration's channels (0: they're given by a program config element in the stream).
    pub channels: u16,
    /// Samples a frame gives (1024, or 960), before SBR doubles them.
    pub frame_length: u32,
    /// The rate SBR gives, when it's signalled explicitly.
    pub sbr_rate: Option<u32>,
}

const RATES: [u32; 13] = [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350];

/// The channels of each channel configuration (ISO/IEC 14496-3 1.6.3.5; 13 is 22.2).
fn channels_of(config: u8) -> Option<u16> {
    match config {
        0..=6 => Some(u16::from(config)),
        7 | 12 => Some(8),
        11 => Some(7),
        13 => Some(24),
        14 => Some(8),
        _ => None,
    }
}

/// Bits read from the most significant first.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn read(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.at / 8)?;
            v = (v << 1) | u32::from((byte >> (7 - self.at % 8)) & 1);
            self.at += 1;
        }
        Some(v)
    }

    fn object_type(&mut self) -> Option<u8> {
        let t = self.read(5)?;
        Some(if t == 31 { 32 + self.read(6)? } else { t } as u8)
    }

    fn rate(&mut self) -> Option<u32> {
        let index = self.read(4)?;
        if index == 15 { self.read(24) } else { RATES.get(index as usize).copied() }
    }
}

/// Reads an AudioSpecificConfig, when it's one this can tell the decoders of.
pub fn config(asc: &[u8]) -> Option<AacConfig> {
    let mut b = Bits { data: asc, at: 0 };
    let mut object_type = b.object_type()?;
    let sample_rate = b.rate()?;
    let channels = channels_of(b.read(4)? as u8)?;
    let mut sbr_rate = None;
    // Explicit SBR (5) or PS (29): the rate SBR gives, then the type under it
    if matches!(object_type, 5 | 29) {
        sbr_rate = Some(b.rate()?);
        object_type = b.object_type()?;
    }
    // (GASpecificConfig's first bit, for the types that have one, says whether frames are 960 samples)
    let frame_length = if matches!(object_type, 1..=4 | 6 | 7 | 17 | 19..=23) && b.read(1)? == 1 { 960 } else { 1024 };
    (sample_rate > 0).then_some(AacConfig { object_type, sample_rate, channels, frame_length, sbr_rate })
}

/// A two-byte AudioSpecificConfig for an object type, rate index and channel configuration (as ADTS gives them).
pub fn config_bytes(object_type: u8, rate_index: u8, channels: u8) -> [u8; 2] {
    let v = (u16::from(object_type & 0x1F) << 11) | (u16::from(rate_index & 0xF) << 7) | (u16::from(channels & 0xF) << 3);
    v.to_be_bytes()
}

/// Whether `data` starts with an ADTS header's sync word (twelve set bits, then layer 0, which MP3 never has).
pub fn is_adts(data: &[u8]) -> bool {
    data.len() > 1 && data[0] == 0xFF && data[1] & 0xF6 == 0xF0
}

/// An ADTS stream's setup (from its first frame's header) and each frame's raw data, without headers. Frames whose
/// header doesn't agree with the first's end the stream, as where a file is cut off.
pub fn adts(data: &[u8]) -> Option<(Vec<u8>, Vec<&[u8]>)> {
    let mut frames = Vec::new();
    let mut setup = None;
    let mut at = 0usize;
    while let Some(h) = data.get(at..at + 7) {
        if !is_adts(h) {
            break;
        }
        let protected = h[1] & 1 == 0;
        let object_type = (h[2] >> 6) + 1;
        let rate_index = (h[2] >> 2) & 0xF;
        let channels = ((h[2] & 1) << 2) | (h[3] >> 6);
        let length = (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
        let blocks = h[6] & 3;
        let header = if protected { 9 } else { 7 };
        let this = config_bytes(object_type, rate_index, channels);
        if *setup.get_or_insert(this) != this || length < header || blocks != 0 || rate_index > 12 {
            break;
        }
        let Some(frame) = data.get(at + header..at + length) else { break };
        frames.push(frame);
        at += length;
    }
    Some((setup?.to_vec(), frames))
}

/// An MPEG-4 ES descriptor around an AudioSpecificConfig, as MP4's `esds` holds one and Apple's AAC decoder takes
/// it for a magic cookie (as FFmpeg's AudioToolbox decoder gives it): an ES descriptor (tag 3), its decoder config
/// (tag 4: AAC, an audio stream), the config itself (tag 5), and an SL config (tag 6), each length in four bytes
/// (seven bits a byte, the most significant first, every byte but the last marked as going on).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn es_descriptor(config: &[u8]) -> Vec<u8> {
    let length = |n: usize| [0x80 | ((n >> 21) & 0x7F) as u8, 0x80 | ((n >> 14) & 0x7F) as u8, 0x80 | ((n >> 7) & 0x7F) as u8, (n & 0x7F) as u8];
    let mut specific = vec![5];
    specific.extend(length(config.len()));
    specific.extend_from_slice(config);
    let mut decoder = vec![4];
    decoder.extend(length(13 + specific.len()));
    decoder.extend([0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    decoder.extend(specific);
    let mut es = vec![3];
    es.extend(length(3 + decoder.len() + 6));
    es.extend([0, 0, 0]);
    es.extend(decoder);
    es.extend([6, 0x80, 0x80, 0x80, 1, 2]);
    es
}

/// HEAACWAVEINFO's fields after its WAVEFORMATEX (raw AAC, no profile and level given), then the
/// AudioSpecificConfig: what Media Foundation's AAC decoder takes as its type's user data.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn heaac_user_data(config: &[u8]) -> Vec<u8> {
    let mut data = vec![0, 0, 0xFE, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    data.extend_from_slice(config);
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_audio_specific_config_gives_its_rate_channels_and_frame_length() {
        // AAC-LC, 44.1 kHz, stereo
        assert_eq!(config(&[0x12, 0x10]), Some(AacConfig { object_type: 2, sample_rate: 44_100, channels: 2, frame_length: 1024, sbr_rate: None }));
        assert_eq!(config_bytes(2, 4, 2), [0x12, 0x10]);
        // 960-sample frames
        assert_eq!(config(&[0x12, 0x14]).unwrap().frame_length, 960);
        // HE-AAC signalled explicitly: SBR (5) at 24 kHz, 48 kHz out, AAC-LC under it
        let he = config(&[0x2B, 0x11, 0x88, 0x00]).unwrap();
        assert_eq!((he.object_type, he.sample_rate, he.channels, he.sbr_rate), (2, 24_000, 2, Some(48_000)));
        // A rate given in full, and 7.1 (configuration 7)
        assert_eq!(config(&[0x17, 0x80, 0x17, 0x70, 0x38]).map(|c| (c.sample_rate, c.channels)), Some((12_000, 8)));
        assert_eq!(config(&[0x12]), None, "cut short");
        assert_eq!(config(&[0x16, 0x90]), None, "a rate index that isn't one (13)");
    }

    #[test]
    fn adts_frames_lose_their_headers_and_give_the_setup() {
        // Two frames, 44.1 kHz stereo AAC-LC, of 3 and 2 bytes after their 7-byte headers
        let header = |length: usize| [0xFF, 0xF1, 0x50, 0x80 | (length >> 11) as u8, (length >> 3) as u8, ((length & 7) << 5) as u8 | 0x1F, 0xFC];
        let mut stream = header(10).to_vec();
        stream.extend([1, 2, 3]);
        stream.extend(header(9));
        stream.extend([4, 5]);
        assert!(is_adts(&stream) && !is_adts(&[0xFF, 0xFB, 0x90]));
        let (setup, frames) = adts(&stream).unwrap();
        assert_eq!(setup, [0x12, 0x10]);
        assert_eq!(frames, [&[1, 2, 3][..], &[4, 5]]);
        // Cut off partway through the second: the first only
        assert_eq!(adts(&stream[..stream.len() - 1]).unwrap().1.len(), 1);
        assert_eq!(adts(b"not adts"), None);
    }

    #[test]
    fn damaged_bytes_never_panic() {
        let mut seed = 0x9E37_79B9_u32;
        for _ in 0..20_000 {
            let len = (seed % 24) as usize;
            let bytes: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect();
            let mut adts_like = vec![0xFF, 0xF1];
            adts_like.extend(&bytes);
            let _ = (config(&bytes), adts(&bytes), adts(&adts_like));
        }
    }

    /// Apple's magic cookie is an ES descriptor around the config, laid out as MP4's `esds` holds one; Windows' user
    /// data is HEAACWAVEINFO's 12 bytes, then the config.
    #[test]
    fn the_setups_other_systems_take_hold_the_config() {
        let cookie = es_descriptor(&[0x12, 0x10]);
        // (Its ES_ID and flags, a decoder config of 13 bytes and the config's 7, and the SL config's 6)
        assert_eq!(cookie[..5], [3, 0x80, 0x80, 0x80, 3 + 25 + 6]);
        assert_eq!(cookie.len(), 5 + 34);
        assert_eq!(cookie[8..14], [4, 0x80, 0x80, 0x80, 20, 0x40]);
        assert!(cookie.ends_with(&[5, 0x80, 0x80, 0x80, 2, 0x12, 0x10, 6, 0x80, 0x80, 0x80, 1, 2]));
        // A config too long for one byte's seven bits (one with a program config element and its comment, say):
        // each length still says what follows it, to the descriptor's end
        let long = es_descriptor(&[0x12; 200]);
        let said = |at: usize| long[at + 1..at + 5].iter().fold(0usize, |n, &b| (n << 7) | usize::from(b & 0x7F));
        assert_eq!((long[0], said(0)), (3, long.len() - 5));
        assert_eq!((long[8], said(8)), (4, 13 + 5 + 200));
        assert_eq!((long[26], said(26)), (5, 200));
        assert!(long[1..4].iter().all(|b| b & 0x80 != 0) && long[4] & 0x80 == 0);
        let user_data = heaac_user_data(&[0x12, 0x10]);
        assert_eq!((user_data.len(), &user_data[..4], &user_data[12..]), (14, &[0, 0, 0xFE, 0][..], &[0x12, 0x10][..]));
    }
}
