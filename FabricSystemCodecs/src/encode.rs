//! H.264 video and AAC sound encoded by the computer's own encoders, as their decoding is: Media Foundation on
//! Windows (AMD's, Intel's or NVIDIA's encoder where the driver offers one, else Microsoft's on the CPU),
//! VideoToolbox and AudioToolbox on macOS, and FFmpeg's libavcodec loaded at run time elsewhere (VAAPI where it
//! works, else NVENC, Quick Sync, x264 or OpenH264, whichever it has). The systems' licences cover their encoders,
//! as they do their decoders.
//!
//! Video goes in as NV12 (BT.709, limited range: a picture's luma rows, then its chroma rows of Cb and Cr in turn
//! at half its width and height, every row packed), its sides even. It comes out as MP4 keeps it: each frame's units
//! after their four-byte lengths, its parameter sets gathered into the stream's `avcC` ([`VideoEncoder::config`]),
//! with no B-frames, so frames come out in the order they went in. Sound goes in as interleaved `f32` samples and
//! comes out as AAC-LC's raw frames with its AudioSpecificConfig.

use crate::{CodecError, nal};

#[cfg(all(unix, not(target_vendor = "apple")))]
use crate::ffmpeg_encode as system;
#[cfg(windows)]
use crate::media_foundation_encode as system;
#[cfg(target_os = "macos")]
use crate::apple_encode as system;

#[cfg(not(any(windows, unix)))]
mod system {
    //! No encoders this knows of here.
    use super::{AudioSettings, CodecError, EncodedSound, Packer, VideoSettings};

    fn none(what: &str) -> CodecError {
        CodecError::Missing(format!("{what} can't be encoded on this system."))
    }

    pub struct Video;

    impl Video {
        pub fn open(_settings: &VideoSettings) -> Result<Video, CodecError> {
            Err(none("H.264"))
        }
        pub fn name(&self) -> &str {
            ""
        }
        pub fn hardware(&self) -> bool {
            false
        }
        pub fn encode(&mut self, _nv12: &[u8], _pts: i64, _out: &mut Packer) -> Result<(), CodecError> {
            Ok(())
        }
        pub fn finish(&mut self, _out: &mut Packer) -> Result<(), CodecError> {
            Ok(())
        }
    }

    pub fn encode_aac(_settings: &AudioSettings, _samples: &[f32]) -> Result<EncodedSound, CodecError> {
        Err(none("AAC"))
    }
}

/// How video is to be encoded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoSettings {
    /// The picture's size, each side even.
    pub width: u32,
    pub height: u32,
    /// Frames a second, as a fraction (`fps_num` / `fps_den`: 60 / 1, or 60000 / 1001).
    pub fps_num: u32,
    pub fps_den: u32,
    /// The bit rate aimed for, in bits a second.
    pub bit_rate: u32,
    /// Frames from one key frame to the next, at most.
    pub key_interval: u32,
}

impl VideoSettings {
    /// A picture's bytes as NV12, packed.
    pub fn frame_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 3 / 2
    }

    /// The settings' fault, if any: sides zero or odd, no frame rate, no bit rate.
    pub fn fault(&self) -> Option<String> {
        if self.width == 0 || self.height == 0 || self.width % 2 == 1 || self.height % 2 == 1 {
            Some(format!("H.264 needs even sides, not {}x{}.", self.width, self.height))
        } else if self.fps_num == 0 || self.fps_den == 0 {
            Some(String::from("The frame rate is missing."))
        } else if self.bit_rate == 0 {
            Some(String::from("The bit rate is missing."))
        } else {
            None
        }
    }

    /// A good bit rate for live recording at this size and frame rate: about 0.1 bits a pixel a frame (some 16
    /// Mb/s at 1080p and 60), as game capture uses.
    pub fn bit_rate_for(width: u32, height: u32, fps: f64) -> u32 {
        (f64::from(width) * f64::from(height) * fps * 0.12).clamp(1_000_000.0, 200_000_000.0) as u32
    }
}

/// A frame encoded: its units after their four-byte lengths (no parameter sets: those are in the `avcC`), its
/// times in frames (as given to [`VideoEncoder::encode`]), and whether it's a key frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    pub pts: i64,
    pub key: bool,
}

/// What the system encoders give, as MP4 keeps it: frames gathered from Annex B (or units already split), the
/// parameter sets kept for the `avcC`. The system encoders feed it; [`VideoEncoder`] hands its packets on.
#[derive(Default)]
pub struct Packer {
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    packets: Vec<Packet>,
}

impl Packer {
    /// A frame's units as Annex B (what Media Foundation and libavcodec give), at `pts`.
    pub fn annex_b(&mut self, stream: &[u8], pts: i64) {
        let units = nal::annex_b(stream);
        self.units(units, pts);
    }

    /// A frame's units, each after its length of `length_size` bytes (what VideoToolbox gives), at `pts`.
    pub fn length_prefixed(&mut self, frame: &[u8], length_size: usize, pts: i64) -> Result<(), CodecError> {
        let units = nal::length_prefixed(frame, length_size).ok_or_else(|| CodecError::Decode(String::from("The encoder gave a damaged frame.")))?;
        self.units(units, pts);
        Ok(())
    }

    /// Parameter sets given apart from the frames (a stream's setup, as VideoToolbox and libavcodec's global
    /// header give them): each a whole unit.
    pub fn parameter_sets<'a>(&mut self, units: impl IntoIterator<Item = &'a [u8]>) {
        for unit in units {
            match nal::h264_type(unit) {
                7 => self.sps = Some(unit.to_vec()),
                8 => self.pps = Some(unit.to_vec()),
                _ => {}
            }
        }
    }

    /// A frame's units: parameter sets kept aside, access unit delimiters and SEI dropped, the rest its packet.
    fn units(&mut self, units: Vec<&[u8]>, pts: i64) {
        let mut kept = Vec::new();
        let mut key = false;
        for unit in units {
            match nal::h264_type(unit) {
                7 | 8 => self.parameter_sets([unit]),
                // (Delimiters, SEI (x264's own options in plain text, timing), and filler aren't kept)
                6 | 9 | 12 => {}
                kind => {
                    key |= kind == 5;
                    kept.push(unit);
                }
            }
        }
        if !kept.is_empty() {
            self.packets.push(Packet { data: nal::to_length_prefixed(kept), pts, key });
        }
    }

    /// The `avcC` of the parameter sets seen, once both have been.
    pub fn config(&self) -> Option<Vec<u8>> {
        Some(nal::avc_config(self.sps.as_ref()?, self.pps.as_ref()?))
    }

    fn take(&mut self) -> Vec<Packet> {
        std::mem::take(&mut self.packets)
    }
}

/// An H.264 encoder: the computer's own.
pub struct VideoEncoder {
    video: system::Video,
    settings: VideoSettings,
    packer: Packer,
}

impl VideoEncoder {
    /// The computer's H.264 encoder for `settings`, on its GPU's where it has one. The error says what's missing
    /// when it has none.
    pub fn new(settings: VideoSettings) -> Result<VideoEncoder, CodecError> {
        if let Some(fault) = settings.fault() {
            return Err(CodecError::Setup(fault));
        }
        Ok(VideoEncoder { video: system::Video::open(&settings)?, settings, packer: Packer::default() })
    }

    /// Which encoder it is ("VAAPI", "Media Foundation: AMD H.264 Encoder MFT", "VideoToolbox"), for logs.
    pub fn name(&self) -> &str {
        self.video.name()
    }

    /// Whether it encodes on the GPU (or other hardware) rather than the CPU.
    pub fn hardware(&self) -> bool {
        self.video.hardware()
    }

    /// The settings it was made with.
    pub fn settings(&self) -> &VideoSettings {
        &self.settings
    }

    /// Encodes a picture (NV12, packed: see the module docs) shown at frame `pts`, giving the frames ready since:
    /// maybe none while the encoder holds some back.
    pub fn encode(&mut self, nv12: &[u8], pts: i64) -> Result<Vec<Packet>, CodecError> {
        if nv12.len() != self.settings.frame_bytes() {
            return Err(CodecError::Setup(format!("An NV12 picture of {}x{} is {} bytes, not {}.", self.settings.width, self.settings.height, self.settings.frame_bytes(), nv12.len())));
        }
        self.video.encode(nv12, pts, &mut self.packer)?;
        Ok(self.packer.take())
    }

    /// The frames still held, at the stream's end.
    pub fn finish(&mut self) -> Result<Vec<Packet>, CodecError> {
        self.video.finish(&mut self.packer)?;
        Ok(self.packer.take())
    }

    /// The stream's `avcC` (its parameter sets), once known: at the latest with the first frame.
    pub fn config(&self) -> Option<Vec<u8>> {
        self.packer.config()
    }
}

/// How sound is to be encoded (AAC-LC).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioSettings {
    pub sample_rate: u32,
    pub channels: u16,
    /// Bits a second (192 000 for stereo is plenty).
    pub bit_rate: u32,
}

/// Sound encoded as AAC: its AudioSpecificConfig, its raw frames in order (each `frame_length` samples a channel),
/// and the samples a channel the encoder put before the sound's own (its priming), to be skipped (MP4's edit list).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedSound {
    pub config: Vec<u8>,
    pub packets: Vec<Vec<u8>>,
    pub frame_length: u32,
    pub priming: u32,
    pub sample_rate: u32,
    pub channels: u16,
}

/// Encodes `samples` (interleaved, from -1 to 1) as AAC-LC with the computer's own encoder.
pub fn encode_aac(settings: &AudioSettings, samples: &[f32]) -> Result<EncodedSound, CodecError> {
    if settings.channels == 0 || settings.sample_rate == 0 || !samples.len().is_multiple_of(usize::from(settings.channels)) {
        return Err(CodecError::Setup(String::from("The sound's channels or rate are missing, or its samples aren't whole frames.")));
    }
    system::encode_aac(settings, samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Annex B frames are kept as MP4 keeps them: parameter sets into the `avcC`, delimiters and SEI dropped, an IDR
    /// slice a key frame; units already split go the same way.
    #[test]
    fn frames_are_packed_as_mp4_keeps_them() {
        let mut packer = Packer::default();
        assert_eq!(packer.config(), None);
        let sps: &[u8] = &[0x67, 0x64, 0x00, 0x28, 0xAC];
        let pps: &[u8] = &[0x68, 0xEE, 0x3C];
        packer.annex_b(&nal::to_annex_b([&[0x09, 0x10][..], sps, pps, &[0x06, 5, 1], &[0x65, 0x88, 1]]), 0);
        packer.annex_b(&nal::to_annex_b([&[0x09, 0x30][..], &[0x41, 0x9A, 2]]), 1);
        packer.length_prefixed(&nal::to_length_prefixed([&[0x41, 0x9A, 3][..]]), 4, 2).unwrap();
        assert!(packer.length_prefixed(&[0, 0, 0, 9, 1], 4, 3).is_err());
        let packets = packer.take();
        assert_eq!(packets, [
            Packet { data: nal::to_length_prefixed([&[0x65, 0x88, 1][..]]), pts: 0, key: true },
            Packet { data: nal::to_length_prefixed([&[0x41, 0x9A, 2][..]]), pts: 1, key: false },
            Packet { data: nal::to_length_prefixed([&[0x41, 0x9A, 3][..]]), pts: 2, key: false },
        ]);
        let config = packer.config().unwrap();
        assert_eq!(nal::avcc(&config), Some(nal::ParameterSets { length_size: 4, sets: vec![sps.to_vec(), pps.to_vec()] }));
    }

    /// Settings with odd sides, no frame rate or no bit rate refuse before any encoder is asked; the bit rate for
    /// live recording grows with the pixels a second.
    #[test]
    fn settings_are_checked_first() {
        let fine = VideoSettings { width: 1920, height: 1080, fps_num: 60, fps_den: 1, bit_rate: 16_000_000, key_interval: 120 };
        assert_eq!(fine.fault(), None);
        assert_eq!(fine.frame_bytes(), 1920 * 1080 * 3 / 2);
        assert!(matches!(VideoEncoder::new(VideoSettings { width: 1921, ..fine }), Err(CodecError::Setup(_))));
        assert!(VideoSettings { fps_den: 0, ..fine }.fault().is_some());
        assert!(VideoSettings { bit_rate: 0, ..fine }.fault().is_some());
        let hd = VideoSettings::bit_rate_for(1920, 1080, 60.0);
        assert!((14_000_000..18_000_000).contains(&hd), "{hd}");
        assert!(VideoSettings::bit_rate_for(3840, 2160, 60.0) > hd);
        assert!(matches!(encode_aac(&AudioSettings { sample_rate: 48_000, channels: 2, bit_rate: 192_000 }, &[0.0; 3]), Err(CodecError::Setup(_))));
    }
}
