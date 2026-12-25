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
//!
//! H.264 and AAC-LC are encoded by the computer's own encoders too ([`VideoEncoder`], [`encode_aac`]: see
//! [`encode`]): Media Foundation's on Windows, VideoToolbox and AudioToolbox on macOS, and libavcodec's elsewhere.

pub mod aac;
pub mod encode;
pub mod nal;
pub mod yuv;

pub use encode::{AudioSettings, EncodedSound, Packet, VideoEncoder, VideoSettings, encode_aac};

#[cfg(all(unix, not(target_vendor = "apple")))]
mod ffmpeg;
#[cfg(all(unix, not(target_vendor = "apple")))]
use ffmpeg as system;
#[cfg(all(unix, not(target_vendor = "apple")))]
mod ffmpeg_encode;

#[cfg(windows)]
mod media_foundation;
#[cfg(windows)]
use media_foundation as system;
#[cfg(any(windows, test))]
mod media_foundation_encode;

#[cfg(target_os = "macos")]
mod apple;
#[cfg(target_os = "macos")]
use apple as system;
#[cfg(any(target_os = "macos", test))]
mod apple_encode;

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

/// A video decoder: the computer's own, or a stand-in ([`VideoDecoder::from_backend`]).
pub struct VideoDecoder {
    inner: Inner,
}

enum Inner {
    System(system::Video),
    Backend(Box<dyn VideoBackend>),
}

/// What a video decoder does, for a stand-in of the computer's own (tests give one written in Rust, so they need no
/// decoder installed). Fed as [`VideoDecoder`] is.
#[doc(hidden)]
pub trait VideoBackend: Send {
    fn decode(&mut self, frame: &[u8], tag: i64) -> Result<Vec<Picture>, CodecError>;
    fn finish(&mut self) -> Result<Vec<Picture>, CodecError>;
    fn reset(&mut self);

    /// As [`VideoDecoder::skip_before`]: a backend may give every picture whole.
    fn skip_before(&mut self, _tag: i64) {}
}

/// Where decoders come from: the computer's own ([`computer`]), or stand-ins a test gives (Fabric Media's player
/// takes them, so its tests need no decoder installed).
#[doc(hidden)]
pub trait Decoders: Send + Sync {
    /// A video decoder for `codec`, given a setup already checked to be readable (or empty, for Annex B).
    fn video(&self, codec: VideoCodec, config: &[u8]) -> Result<VideoDecoder, CodecError>;
    /// AAC decoded, given a setup already checked to be readable and the channels it says (0: in the stream).
    fn aac(&self, config: &[u8], channels: u16, packets: &[&[u8]]) -> Result<Sound, CodecError>;
}

/// The computer's own decoders.
struct Computer;

impl Decoders for Computer {
    fn video(&self, codec: VideoCodec, config: &[u8]) -> Result<VideoDecoder, CodecError> {
        Ok(VideoDecoder { inner: Inner::System(system::Video::open(codec, config)?) })
    }

    fn aac(&self, config: &[u8], channels: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
        system::decode_aac(config, channels, packets)
    }
}

/// The computer's own decoders, which [`VideoDecoder::new`] and [`decode_aac`] use.
#[doc(hidden)]
pub fn computer() -> &'static dyn Decoders {
    &Computer
}

impl VideoDecoder {
    /// A decoder for `codec`, given the stream's setup (`avcC` for H.264, `hvcC` for HEVC, as MP4 and Matroska keep
    /// them; empty for Annex B frames that carry their own). The error says what's missing when the computer has no
    /// decoder for it.
    pub fn new(codec: VideoCodec, config: &[u8]) -> Result<VideoDecoder, CodecError> {
        VideoDecoder::new_in(computer(), codec, config)
    }

    /// As [`VideoDecoder::new`], from `decoders`.
    #[doc(hidden)]
    pub fn new_in(decoders: &dyn Decoders, codec: VideoCodec, config: &[u8]) -> Result<VideoDecoder, CodecError> {
        let read = match codec {
            VideoCodec::H264 => nal::avcc(config),
            VideoCodec::Hevc => nal::hvcc(config),
        };
        if !config.is_empty() && read.is_none_or(|sets| sets.sets.is_empty()) {
            let what = if codec == VideoCodec::H264 { "avcC" } else { "hvcC" };
            return Err(CodecError::Setup(format!("The {} setup (its {what}) is damaged.", codec.name())));
        }
        decoders.video(codec, config)
    }

    /// A decoder doing what `backend` does: a stand-in's.
    #[doc(hidden)]
    pub fn from_backend(backend: Box<dyn VideoBackend>) -> VideoDecoder {
        VideoDecoder { inner: Inner::Backend(backend) }
    }

    /// Decodes a frame (in the order they're stored), tagged `tag`, giving the pictures ready since: none while the
    /// decoder holds frames back to put them in order, and maybe more than one after.
    pub fn decode(&mut self, frame: &[u8], tag: i64) -> Result<Vec<Picture>, CodecError> {
        match &mut self.inner {
            Inner::System(video) => video.decode(frame, tag),
            Inner::Backend(backend) => backend.decode(frame, tag),
        }
    }

    /// Pictures tagged below `tag` won't be shown (they're decoded for those after them): from now on they may be given
    /// without their pixels (`rgba` empty), which take longer to work out than some take to decode.
    pub fn skip_before(&mut self, tag: i64) {
        match &mut self.inner {
            #[cfg(any(windows, all(unix, not(target_vendor = "apple"))))]
            Inner::System(video) => video.skip_before(tag),
            // (VideoToolbox gives them as RGB itself)
            #[cfg(not(any(windows, all(unix, not(target_vendor = "apple")))))]
            Inner::System(_) => {}
            Inner::Backend(backend) => backend.skip_before(tag),
        }
    }

    /// The pictures still held, at the stream's end; then it takes frames again as from the start.
    pub fn finish(&mut self) -> Result<Vec<Picture>, CodecError> {
        match &mut self.inner {
            Inner::System(video) => video.finish(),
            Inner::Backend(backend) => backend.finish(),
        }
    }

    /// Forgets what it holds, to decode from another key frame (a seek).
    pub fn reset(&mut self) {
        match &mut self.inner {
            Inner::System(video) => video.reset(),
            Inner::Backend(backend) => backend.reset(),
        }
    }
}

/// Decodes AAC: its AudioSpecificConfig, and its packets (raw frames, as MP4 and Matroska keep them) in order. A
/// packet that can't be decoded is passed over as a frame's silence, so what follows keeps its time.
pub fn decode_aac(config: &[u8], packets: &[&[u8]]) -> Result<Sound, CodecError> {
    decode_aac_in(computer(), config, packets)
}

/// As [`decode_aac`], by `decoders`.
#[doc(hidden)]
pub fn decode_aac_in(decoders: &dyn Decoders, config: &[u8], packets: &[&[u8]]) -> Result<Sound, CodecError> {
    let setup = aac::config(config).ok_or_else(|| CodecError::Setup(String::from("The AAC setup (its AudioSpecificConfig) is damaged.")))?;
    decoders.aac(config, setup.channels, packets)
}

/// A decoded frame of sound: its channels and samples, interleaved; or why it can't be read.
#[cfg_attr(not(any(windows, unix)), allow(dead_code))]
pub(crate) type SoundFrame = Result<(u16, Vec<f32>), String>;

/// The most samples a whole sound decodes to (all channels: 4 GB of them, about three hours of 48 kHz stereo), as the
/// other sound decoders' (a test's, few enough to reach).
#[cfg_attr(not(any(windows, unix)), allow(dead_code))]
const MOST_SAMPLES: usize = if cfg!(test) { 1 << 22 } else { 1 << 30 };

/// Each packet's frames gathered into one sound, as every system's AAC decoder gives them.
#[derive(Default)]
#[cfg_attr(not(any(windows, unix)), allow(dead_code))]
pub(crate) struct Gathered {
    channels: u16,
    samples: Vec<f32>,
    /// Samples a channel's last frame held, for the silence of one that's lost.
    frame: usize,
    /// Frames lost before the first one decoded, whose length isn't known until then.
    lost_first: usize,
    said: Option<String>,
    /// It came to more than is held at once: nothing more is kept, and it ends as an error.
    too_long: bool,
}

#[cfg_attr(not(any(windows, unix)), allow(dead_code))]
impl Gathered {
    /// Whether there's room for `more` samples, else the sound is too long.
    fn room(&mut self, more: usize) -> bool {
        self.too_long |= self.samples.len().saturating_add(more) > MOST_SAMPLES || self.samples.try_reserve(more).is_err();
        !self.too_long
    }

    /// A packet's frames (each its channels and samples, or why it can't be read), or why the packet couldn't be
    /// decoded.
    pub(crate) fn add(&mut self, packet: Result<Vec<SoundFrame>, CodecError>) {
        let frames = match packet {
            Ok(frames) => frames,
            Err(why) => vec![Err(why.to_string())],
        };
        for frame in frames {
            if self.too_long {
                return;
            }
            match frame {
                Ok((channels, samples)) if channels > 0 && (self.channels == 0 || self.channels == channels) => {
                    self.channels = channels;
                    self.frame = samples.len() / usize::from(channels);
                    // (Frames lost before the first decoded: their silence, now its length is known, so it keeps its
                    // time)
                    let lost = std::mem::take(&mut self.lost_first) * self.frame * usize::from(channels);
                    if !self.room(lost.saturating_add(samples.len())) {
                        return;
                    }
                    self.samples.resize(self.samples.len() + lost, 0.0);
                    self.samples.extend(samples);
                }
                Ok(_) => self.said = Some(String::from("its channels changed partway")),
                Err(why) => {
                    self.said = Some(why);
                    if self.channels == 0 {
                        self.lost_first += 1;
                    }
                    let silence = self.frame * usize::from(self.channels);
                    if self.room(silence) {
                        self.samples.resize(self.samples.len() + silence, 0.0);
                    }
                }
            }
        }
    }

    /// The sound, at the rate the decoder gave.
    pub(crate) fn finish(self, rate: Option<u32>) -> Result<Sound, CodecError> {
        if self.too_long {
            return Err(CodecError::Decode(String::from("This AAC sound is too long to decode whole.")));
        }
        match rate {
            Some(sample_rate) if self.channels > 0 && !self.samples.is_empty() => Ok(Sound { sample_rate, channels: self.channels, samples: self.samples }),
            _ => Err(CodecError::Decode(format!("This AAC sound couldn't be decoded{}.", self.said.map(|why| format!(": {}", why.trim_end_matches('.'))).unwrap_or_default()))),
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
        // (One lost before any is decoded: its silence comes once the first says how long a frame is)
        gathered.add(Err(CodecError::Decode(String::from("damaged"))));
        gathered.add(Ok(vec![Ok((2, vec![0.5; 8]))]));
        gathered.add(Err(CodecError::Decode(String::from("damaged"))));
        gathered.add(Ok(vec![Ok((1, vec![0.25; 4])), Ok((2, vec![-0.5; 8]))]));
        let sound = gathered.finish(Some(44_100)).unwrap();
        assert_eq!((sound.sample_rate, sound.channels), (44_100, 2));
        assert_eq!(sound.samples, [[0.0; 8], [0.5; 8], [0.0; 8], [-0.5; 8]].concat());
        let mut nothing = Gathered::default();
        nothing.add(Err(CodecError::Decode(String::from("Decoding failed."))));
        assert_eq!(nothing.finish(Some(44_100)), Err(CodecError::Decode(String::from("This AAC sound couldn't be decoded: Decoding failed."))));
        assert_eq!(VideoCodec::Hevc.name(), "HEVC");
    }

    /// A sound past the most kept ends as an error, its lost frames' silence counted too.
    #[test]
    fn a_sound_too_long_is_refused() {
        let mut gathered = Gathered::default();
        gathered.add(Ok(vec![Ok((2, vec![0.5; MOST_SAMPLES / 2]))]));
        gathered.add(Err(CodecError::Decode(String::from("damaged"))));
        assert!(!gathered.too_long);
        gathered.add(Err(CodecError::Decode(String::from("damaged"))));
        assert!(gathered.finish(Some(44_100)).unwrap_err().to_string().contains("too long"));
    }

    /// Stand-in decoders: the codec and setup each was asked for, and a video decoder that gives each frame's
    /// picture at once and one more at the end.
    #[derive(Default)]
    struct Asked(std::sync::Mutex<Vec<String>>);

    struct Echo(Vec<i64>);

    impl VideoBackend for Echo {
        fn decode(&mut self, frame: &[u8], tag: i64) -> Result<Vec<Picture>, CodecError> {
            self.0.push(tag);
            Ok(vec![Picture { tag, width: 1, height: 1, rgba: frame.to_vec() }])
        }
        fn finish(&mut self) -> Result<Vec<Picture>, CodecError> {
            Ok(vec![Picture { tag: -1, width: 1, height: 1, rgba: Vec::new() }])
        }
        fn reset(&mut self) {
            self.0.clear();
        }
    }

    impl Decoders for Asked {
        fn video(&self, codec: VideoCodec, config: &[u8]) -> Result<VideoDecoder, CodecError> {
            self.0.lock().unwrap().push(format!("{} {config:?}", codec.name()));
            Ok(VideoDecoder::from_backend(Box::new(Echo(Vec::new()))))
        }
        fn aac(&self, config: &[u8], channels: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
            self.0.lock().unwrap().push(format!("AAC {config:?} {channels} {}", packets.len()));
            Ok(Sound { sample_rate: 8_000, channels, samples: vec![0.0; packets.len()] })
        }
    }

    /// A damaged setup is refused before any decoder is asked for; a readable one (or none, for Annex B) is given
    /// to the decoders as it is, with AAC's channels as its setup says; and a decoder does what its backend does.
    #[test]
    fn setups_are_checked_before_the_decoders_are_asked() {
        let asked = Asked::default();
        assert!(matches!(VideoDecoder::new_in(&asked, VideoCodec::H264, &[1, 0, 0, 0, 0xFF, 0xE1, 0, 9]), Err(CodecError::Setup(why)) if why.contains("avcC")));
        assert!(matches!(VideoDecoder::new_in(&asked, VideoCodec::Hevc, &[1, 2, 3]), Err(CodecError::Setup(why)) if why.contains("hvcC")));
        assert!(matches!(decode_aac_in(&asked, &[0x12], &[]), Err(CodecError::Setup(why)) if why.contains("AudioSpecificConfig")));
        assert!(asked.0.lock().unwrap().is_empty());
        let mut decoder = VideoDecoder::new_in(&asked, VideoCodec::H264, &[]).unwrap();
        assert_eq!(decoder.decode(&[7], 3).unwrap(), [Picture { tag: 3, width: 1, height: 1, rgba: vec![7] }]);
        assert_eq!(decoder.finish().unwrap()[0].tag, -1);
        decoder.reset();
        let sound = decode_aac_in(&asked, &[0x12, 0x10], &[&[1], &[2]]).unwrap();
        assert_eq!((sound.channels, sound.samples.len()), (2, 2));
        assert_eq!(*asked.0.lock().unwrap(), ["H.264 []", "AAC [18, 16] 2 2"]);
    }
}
