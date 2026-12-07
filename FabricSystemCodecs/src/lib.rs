//! H.264 (AVC) and HEVC (H.265) video and AAC sound, decoded by the computer's own decoders rather than any of Fabric
//! Media's, since their patents' licences cover the systems that ship them, never a decoder of its own:
//!
//! - **Linux** (and the other Unixes but macOS): FFmpeg's libavcodec, loaded at run time (`dlopen`, never linked),
//!   any version from FFmpeg 4 to 9. A computer without it is told to install ffmpeg.
//! - **Windows:** Media Foundation's H.264, HEVC and AAC decoders (MFTs), their COM interfaces declared here. HEVC's
//!   needs Microsoft's HEVC Video Extensions where Windows didn't come with it.
//! - **macOS:** VideoToolbox for video, AudioToolbox's AudioConverter for AAC.
//!
//! Video's frames are given as their containers hold them: after their lengths with the stream's setup (`avcC` or
//! `hvcC`, from MP4 or Matroska), or as Annex B with no setup. Pictures come out as RGBA, each with the tag its
//! frame was given, in the order they're shown (Windows and Linux) or decoded (macOS), so a player places each by its
//! tag. AAC's packets are given with its AudioSpecificConfig ([`aac::adts`] makes one for an ADTS stream), and
//! decoded to interleaved `f32` samples.

pub mod aac;
pub mod nal;
pub mod yuv;

#[cfg(all(unix, not(target_vendor = "apple")))]
mod ffmpeg;
#[cfg(all(unix, not(target_vendor = "apple")))]
use ffmpeg as system;

#[cfg(windows)]
mod media_foundation;
#[cfg(windows)]
use media_foundation as system;

#[cfg(target_os = "macos")]
mod apple;
#[cfg(target_os = "macos")]
use apple as system;

#[cfg(not(any(windows, unix)))]
mod system {
    //! No decoders this knows of here.
    use super::{CodecError, Picture, Sound, VideoCodec};

    fn none(what: &str) -> CodecError {
        CodecError::Missing(format!("{what} can't be decoded on this system."))
    }

    pub struct Video;

    impl Video {
        pub fn open(codec: VideoCodec, _config: &[u8]) -> Result<Video, CodecError> {
            Err(none(codec.name()))
        }
        pub fn decode(&mut self, _data: &[u8], _tag: i64) -> Result<Vec<Picture>, CodecError> {
            Ok(Vec::new())
        }
        pub fn finish(&mut self) -> Result<Vec<Picture>, CodecError> {
            Ok(Vec::new())
        }
        pub fn reset(&mut self) {}
    }

    pub fn decode_aac(_config: &[u8], _channels: u16, _packets: &[&[u8]]) -> Result<Sound, CodecError> {
        Err(none("AAC"))
    }
}

use std::fmt;

/// A video codec the computer decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    H264,
    Hevc,
}

impl VideoCodec {
    /// Its name, as people know it.
    pub fn name(self) -> &'static str {
        match self {
            VideoCodec::H264 => "H.264",
            VideoCodec::Hevc => "HEVC",
        }
    }
}

/// Why something couldn't be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodecError {
    /// This computer has no decoder for it: what to install, or why not.
    Missing(String),
    /// Its setup (`avcC`, `hvcC`, AudioSpecificConfig) is damaged, or one the decoder doesn't take.
    Setup(String),
    /// What was given couldn't be decoded (damaged): what the decoder said.
    Decode(String),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodecError::Missing(why) | CodecError::Setup(why) | CodecError::Decode(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for CodecError {}

/// A picture to show: the tag of the frame it's of, its size, and its pixels, RGBA.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub tag: i64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decoded sound: its rate, its channels, and its samples interleaved (one of each channel in turn, from -1 to 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// A video decoder, the computer's own.
pub struct VideoDecoder {
    inner: system::Video,
}

impl VideoDecoder {
    /// A decoder for `codec`, given the stream's setup (`avcC` for H.264, `hvcC` for HEVC, as MP4 and Matroska keep
    /// them; empty for Annex B frames that carry their own). The error says what's missing when the computer has no
    /// decoder for it.
    pub fn new(codec: VideoCodec, config: &[u8]) -> Result<VideoDecoder, CodecError> {
        let read = match codec {
            VideoCodec::H264 => nal::avcc(config),
            VideoCodec::Hevc => nal::hvcc(config),
        };
        if !config.is_empty() && read.is_none_or(|sets| sets.sets.is_empty()) {
            let what = if codec == VideoCodec::H264 { "avcC" } else { "hvcC" };
            return Err(CodecError::Setup(format!("The {} setup (its {what}) is damaged.", codec.name())));
        }
        Ok(VideoDecoder { inner: system::Video::open(codec, config)? })
    }

    /// Decodes a frame (in the order they're stored), tagged `tag`, giving the pictures ready since: none while the
    /// decoder holds frames back to put them in order, and maybe more than one after.
    pub fn decode(&mut self, frame: &[u8], tag: i64) -> Result<Vec<Picture>, CodecError> {
        self.inner.decode(frame, tag)
    }

    /// The pictures still held, at the stream's end; then it takes frames again as from the start.
    pub fn finish(&mut self) -> Result<Vec<Picture>, CodecError> {
        self.inner.finish()
    }

    /// Forgets what it holds, to decode from another key frame (a seek).
    pub fn reset(&mut self) {
        self.inner.reset();
    }
}

/// Decodes AAC: its AudioSpecificConfig, and its packets (raw frames, as MP4 and Matroska keep them) in order. A
/// packet that can't be decoded is passed over as a frame's silence, so what follows keeps its time.
pub fn decode_aac(config: &[u8], packets: &[&[u8]]) -> Result<Sound, CodecError> {
    let setup = aac::config(config).ok_or_else(|| CodecError::Setup(String::from("The AAC setup (its AudioSpecificConfig) is damaged.")))?;
    system::decode_aac(config, setup.channels, packets)
}

/// A decoded frame of sound: its channels and samples, interleaved; or why it can't be read.
#[cfg_attr(not(any(windows, unix)), allow(dead_code))]
pub(crate) type SoundFrame = Result<(u16, Vec<f32>), String>;

/// Each packet's frames gathered into one sound, as every system's AAC decoder gives them.
#[derive(Default)]
#[cfg_attr(not(any(windows, unix)), allow(dead_code))]
pub(crate) struct Gathered {
    channels: u16,
    samples: Vec<f32>,
    /// Samples a channel's last frame held, for the silence of one that's lost.
    frame: usize,
    said: Option<String>,
}

#[cfg_attr(not(any(windows, unix)), allow(dead_code))]
impl Gathered {
    /// A packet's frames (each its channels and samples, or why it can't be read), or why the packet couldn't be
    /// decoded.
    pub(crate) fn add(&mut self, packet: Result<Vec<SoundFrame>, CodecError>) {
        let frames = match packet {
            Ok(frames) => frames,
            Err(why) => vec![Err(why.to_string())],
        };
        for frame in frames {
            match frame {
                Ok((channels, samples)) if channels > 0 && (self.channels == 0 || self.channels == channels) => {
                    self.channels = channels;
                    self.frame = samples.len() / usize::from(channels);
                    self.samples.extend(samples);
                }
                Ok(_) => self.said = Some(String::from("its channels changed partway")),
                Err(why) => {
                    self.said = Some(why);
                    self.samples.resize(self.samples.len() + self.frame * usize::from(self.channels), 0.0);
                }
            }
        }
    }

    /// The sound, at the rate the decoder gave.
    pub(crate) fn finish(self, rate: Option<u32>) -> Result<Sound, CodecError> {
        match rate {
            Some(sample_rate) if self.channels > 0 && !self.samples.is_empty() => Ok(Sound { sample_rate, channels: self.channels, samples: self.samples }),
            _ => Err(CodecError::Decode(format!("This AAC sound couldn't be decoded{}.", self.said.map(|why| format!(": {why}")).unwrap_or_default()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames gather in order; a lost packet becomes a frame's silence, so what follows keeps its time; a frame with
    /// other channels is left out; nothing at all says why.
    #[test]
    fn frames_gather_and_a_lost_packet_keeps_its_time() {
        let mut gathered = Gathered::default();
        gathered.add(Ok(vec![Ok((2, vec![0.5; 8]))]));
        gathered.add(Err(CodecError::Decode(String::from("damaged"))));
        gathered.add(Ok(vec![Ok((1, vec![0.25; 4])), Ok((2, vec![-0.5; 8]))]));
        let sound = gathered.finish(Some(44_100)).unwrap();
        assert_eq!((sound.sample_rate, sound.channels), (44_100, 2));
        assert_eq!(sound.samples, [[0.5; 8], [0.0; 8], [-0.5; 8]].concat());
        let mut nothing = Gathered::default();
        nothing.add(Err(CodecError::Decode(String::from("damaged"))));
        assert_eq!(nothing.finish(Some(44_100)), Err(CodecError::Decode(String::from("This AAC sound couldn't be decoded: damaged."))));
        assert!(decode_aac(&[0x12], &[]).unwrap_err().to_string().contains("AudioSpecificConfig"));
        assert_eq!(VideoCodec::Hevc.name(), "HEVC");
    }
}
