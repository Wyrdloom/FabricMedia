//! Video: a file's first video track read into its compressed frames, each with its time, and a [`Playback`] that
//! gives the picture to show at any moment, decoding forward from where it is, or from the nearest key frame before
//! that moment when it's asked for one behind it or far ahead. VP8, VP9 and AV1 (as turned on), in WebM or Matroska,
//! MP4 or IVF.

use std::sync::Arc;

/// One compressed frame: when it's shown, in seconds from the start, and whether decoding can start at it.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoFrame {
    pub time: f64,
    pub key: bool,
    pub data: Vec<u8>,
}

/// A video codec this decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Vp8,
    Vp9,
    Av1,
}

/// A video track: its codec and the setup it needs (AV1's `av1C`), its picture's size, its frames in the order
/// they're decoded, and how long it lasts.
#[derive(Clone, Debug, PartialEq)]
pub struct Video {
    pub codec: Codec,
    pub config: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub frames: Vec<VideoFrame>,
    pub duration: f64,
}

/// Whether a VP8 frame is a key frame: its tag's first bit is clear.
fn vp8_key(frame: &[u8]) -> bool {
    frame.first().is_some_and(|b| b & 1 == 0)
}

/// Whether a VP9 frame (the first of a superframe) is a key frame, from its uncompressed header: the frame marker,
/// the profile (and a reserved bit in profile 3), show_existing_frame, then frame_type 0.
fn vp9_key(frame: &[u8]) -> bool {
    let Some(&b) = frame.first() else { return false };
    let bit = |n: u32| (b >> (7 - n)) & 1;
    let profile = bit(2) | (bit(3) << 1);
    let at = if profile == 3 { 5 } else { 4 };
    b >> 6 == 2 && bit(at) == 0 && bit(at + 1) == 0
}

/// Whether a frame of `codec` is a key frame by its own bytes, for a container that doesn't say (IVF). AV1's is the
/// first only: its frames are told apart by their headers, which the decoder reads.
fn key_by_bytes(codec: Codec, frame: &[u8], index: usize) -> bool {
    match codec {
        Codec::Vp8 => vp8_key(frame),
        Codec::Vp9 => vp9_key(frame),
        Codec::Av1 => index == 0,
    }
}

/// A codec by the name a container gives it, when this can decode it.
fn codec_named(name: &str) -> Option<Codec> {
    match name {
        #[cfg(feature = "vp8")]
        "V_VP8" | "VP80" | "vp08" => Some(Codec::Vp8),
        #[cfg(feature = "vp9")]
        "V_VP9" | "VP90" | "vp09" => Some(Codec::Vp9),
        #[cfg(feature = "av1")]
        "V_AV1" | "AV01" | "av01" => Some(Codec::Av1),
        _ => None,
    }
}

/// The first video track of a WebM, Matroska or IVF file, when it's one this can decode (VP8). The error says why it
/// isn't.
pub fn read_video(bytes: &[u8]) -> Result<Video, String> {
    if bytes.starts_with(b"DKIF") {
        // IVF: a 32-byte header (its codec, size and frame rate), then each frame's size and time before it
        let u16_at = |at: usize| bytes.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        let u32_at = |at: usize| bytes.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let name = String::from_utf8_lossy(bytes.get(8..12).ok_or("This IVF file is cut short.")?).to_string();
        let codec = codec_named(&name).ok_or_else(|| format!("This video's format ({name}) can't be played yet."))?;
        let header_len = usize::from(u16_at(6)).max(32);
        let per = f64::from(u32_at(20).max(1)) / f64::from(u32_at(16).max(1));
        let mut frames = Vec::new();
        let mut at = header_len;
        while let (Some(size), Some(time)) = (bytes.get(at..at + 4), bytes.get(at + 4..at + 12)) {
            let size = u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize;
            let time = u64::from_le_bytes(time.try_into().unwrap_or_default());
            let Some(data) = at.checked_add(12 + size).and_then(|end| bytes.get(at + 12..end)) else { break };
            frames.push(VideoFrame { time: time as f64 * per, key: key_by_bytes(codec, data, frames.len()), data: data.to_vec() });
            at += 12 + size;
        }
        let duration = frames.last().map_or(0.0, |f| f.time + per);
        return Ok(Video { codec, config: Vec::new(), width: u32::from(u16_at(12)), height: u32::from(u16_at(14)), frames, duration });
    }
    #[cfg(feature = "mp4")]
    if bytes.get(4..8).is_some_and(|b| b == b"ftyp" || b == b"moov") {
        let movie = fabric_mp4::read(bytes).map_err(|e| e.to_string())?;
        let track = movie.first(fabric_mp4::Kind::Video).ok_or("This file has no video.")?;
        let name = String::from_utf8_lossy(&track.codec).to_string();
        let codec = codec_named(&name).ok_or_else(|| format!("This video's format ({}) can't be played yet.", name.trim()))?;
        let scale = f64::from(track.timescale.max(1));
        let mut frames = Vec::with_capacity(track.samples.len());
        for s in &track.samples {
            let data = fabric_mp4::sample_data(bytes, s).ok_or("A video frame is cut off.")?.to_vec();
            frames.push(VideoFrame { time: (s.time as f64 + f64::from(s.composition)) / scale, key: s.sync, data });
        }
        let config = track.config_of(b"av1C").map(<[u8]>::to_vec).unwrap_or_default();
        let duration = track.duration as f64 / scale;
        return Ok(Video { codec, config, width: u32::from(track.width), height: u32::from(track.height), frames, duration });
    }
    #[cfg(feature = "matroska")]
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        let file = fabric_matroska::read(bytes).map_err(|e| e.to_string())?;
        let track = file.first(fabric_matroska::Kind::Video).ok_or("This file has no video.")?;
        let codec = codec_named(&track.codec).ok_or_else(|| format!("This video's format ({}) can't be played yet.", track.codec))?;
        let mut frames = Vec::new();
        for f in file.frames_of(track.number) {
            let data = file.frame_data(bytes, f).ok_or("A video frame is cut off.")?.into_owned();
            frames.push(VideoFrame { time: f.time as f64 / 1e9, key: f.key, data });
        }
        let step = track.default_duration.map_or(0.0, |d| d as f64 / 1e9);
        let duration = file.duration.map(|d| d / 1e9).unwrap_or_else(|| frames.last().map_or(0.0, |f| f.time + step));
        return Ok(Video { codec, config: track.private.clone(), width: track.width as u32, height: track.height as u32, frames, duration });
    }
    Err(String::from("This video's format can't be played yet."))
}

/// A picture to show: its size and its pixels, RGBA.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    /// Which frame it is.
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A decoder for one of the codecs.
enum Decoder {
    #[cfg(feature = "vp8")]
    Vp8(Box<fabric_vp8::Decoder>),
    #[cfg(feature = "vp9")]
    Vp9(Box<fabric_vp9::Decoder>),
    #[cfg(feature = "av1")]
    Av1(Box<fabric_av1::Decoder>),
    /// None this build decodes.
    None,
}

impl Decoder {
    fn new(video: &Video) -> Decoder {
        match video.codec {
            #[cfg(feature = "vp8")]
            Codec::Vp8 => Decoder::Vp8(Box::new(fabric_vp8::Decoder::new())),
            #[cfg(feature = "vp9")]
            Codec::Vp9 => Decoder::Vp9(Box::new(fabric_vp9::Decoder::new())),
            #[cfg(feature = "av1")]
            Codec::Av1 => Decoder::Av1(Box::new(if video.config.is_empty() { fabric_av1::Decoder::new() } else { fabric_av1::Decoder::from_av1c(&video.config).unwrap_or_default() })),
            #[allow(unreachable_patterns)]
            _ => Decoder::None,
        }
    }

    /// The last picture `frame` shows (its size and RGBA), when it shows one.
    fn decode(&mut self, frame: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
        match self {
            #[cfg(feature = "vp8")]
            Decoder::Vp8(d) => d.decode(frame).ok().flatten().map(|p| (p.width, p.height, p.to_rgba())),
            #[cfg(feature = "vp9")]
            Decoder::Vp9(d) => d.decode(frame).ok().and_then(|mut list| list.pop()).map(|p| (p.width, p.height, p.to_rgba())),
            #[cfg(feature = "av1")]
            Decoder::Av1(d) => d.decode(frame).ok().and_then(|mut list| list.pop()).map(|p| (p.width, p.height, p.to_rgba())),
            Decoder::None => None,
        }
    }
}

/// Plays a [`Video`]: [`Playback::frame_at`] gives the picture for a moment, decoding only what it must.
pub struct Playback {
    video: Arc<Video>,
    decoder: Decoder,
    /// The next frame to decode, and the last picture decoded (none before the first).
    next: usize,
    shown: Option<Shown>,
}

/// How far ahead (in frames) decoding on from where it is beats starting again at a key frame.
const DECODE_ON: usize = 90;

impl Playback {
    pub fn new(video: Arc<Video>) -> Self {
        let decoder = Decoder::new(&video);
        Playback { video, decoder, next: 0, shown: None }
    }

    pub fn video(&self) -> &Video {
        &self.video
    }

    /// The frame shown at `seconds`: the last one whose time has come.
    pub fn index_at(&self, seconds: f64) -> Option<usize> {
        let frames = &self.video.frames;
        let after = frames.partition_point(|f| f.time <= seconds);
        after.checked_sub(1).or((!frames.is_empty()).then_some(0))
    }

    /// The picture to show at `seconds`, or None when it's the one last given (nothing new to draw) or the video
    /// has none. Frames that can't be decoded are passed over.
    pub fn frame_at(&mut self, seconds: f64) -> Option<&Shown> {
        let target = self.index_at(seconds)?;
        if self.shown.as_ref().is_some_and(|s| s.index == target) {
            return None;
        }
        let behind = target + 1 < self.next;
        let far = target >= self.next + DECODE_ON;
        if behind || far || self.next == 0 {
            // From the nearest key frame at or before it
            let key = self.video.frames[..=target].iter().rposition(|f| f.key).unwrap_or(0);
            if behind || key > self.next || self.next == 0 {
                self.decoder = Decoder::new(&self.video);
                self.next = key;
            }
        }
        let mut latest = None;
        while self.next <= target {
            let index = self.next;
            self.next += 1;
            if let Some(picture) = self.decoder.decode(&self.video.frames[index].data) {
                latest = Some((index, picture));
            }
        }
        let (index, (width, height, rgba)) = latest?;
        self.shown = Some(Shown { index, width: width as u32, height: height as u32, rgba });
        self.shown.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/FabricVp8/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// The reference's frame `n` (yuv420p, as `make.py` writes it) as RGBA, as the decoder's pictures are drawn.
    fn reference_rgba(yuv: &[u8], width: usize, height: usize, n: usize) -> Vec<u8> {
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let size = width * height + 2 * cw * ch;
        let frame = &yuv[n * size..(n + 1) * size];
        let picture = fabric_vp8::Picture { width, height, y: frame[..width * height].to_vec(), u: frame[width * height..width * height + cw * ch].to_vec(), v: frame[width * height + cw * ch..].to_vec(), y_stride: width, uv_stride: cw, horizontal_scale: 0, vertical_scale: 0 };
        picture.to_rgba()
    }

    #[test]
    fn playback_gives_each_moments_frame_forward_backward_and_after_a_jump() {
        let video = Arc::new(read_video(&fixture("inter.ivf")).unwrap());
        let (w, h) = (video.width as usize, video.height as usize);
        let yuv = fixture("inter.yuv");
        let count = video.frames.len();
        assert!(count > 4 && video.frames[0].key);
        let mut playback = Playback::new(video.clone());
        // Forward, frame by frame, then a moment within the frame shown gives nothing new
        for (n, frame) in video.frames.iter().enumerate() {
            let shown = playback.frame_at(frame.time).expect("a new frame").clone();
            assert_eq!((shown.index, shown.width as usize, shown.height as usize), (n, w, h));
            assert_eq!(shown.rgba, reference_rgba(&yuv, w, h, n), "frame {n}");
        }
        assert!(playback.frame_at(video.frames[count - 1].time + 0.001).is_none());
        // Back to the second frame (decoded again from the key frame), then on to the last
        assert_eq!(playback.frame_at(video.frames[1].time).unwrap().rgba, reference_rgba(&yuv, w, h, 1));
        assert_eq!(playback.frame_at(video.duration).unwrap().rgba, reference_rgba(&yuv, w, h, count - 1));
        // Before the first frame's time, the first frame
        assert_eq!(Playback::new(video).index_at(-1.0), Some(0));
    }

    #[test]
    fn vp8_in_webm_reads_as_its_ivf_does_with_its_sound_beside_it() {
        let ivf = read_video(&fixture("inter.ivf")).unwrap();
        let webm_bytes = std::fs::read(format!("{}/FabricMatroska/tests/fixtures/vp8.webm", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let webm = read_video(&webm_bytes).unwrap();
        assert_eq!((webm.width, webm.height), (ivf.width, ivf.height));
        assert_eq!(webm.frames.iter().map(|f| (&f.data, f.key)).collect::<Vec<_>>(), ivf.frames.iter().map(|f| (&f.data, f.key)).collect::<Vec<_>>());
        assert!(webm.duration > 0.0);
        // (The same file's sound, for a player to play beside it)
        assert_eq!(crate::decode_audio(&webm_bytes).unwrap().sample_rate, 48_000);
    }

    /// Every frame as the stream decodes straight through, as Playback should give it.
    fn straight_through(video: &Video) -> Vec<Option<Vec<u8>>> {
        let mut decoder = Decoder::new(video);
        video.frames.iter().map(|f| decoder.decode(&f.data).map(|(_, _, rgba)| rgba)).collect()
    }

    fn media(path: &str) -> Vec<u8> {
        std::fs::read(format!("{}/{path}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// VP9 and AV1 play as VP8 does: each moment's frame, forward, back and after a jump, as decoding the stream
    /// straight through gives it; and the same stream in WebM and MP4 reads to the same frames, its key frames marked.
    #[test]
    fn vp9_and_av1_play_from_ivf_webm_and_mp4() {
        for (name, codec) in [("vp9", Codec::Vp9), ("av1", Codec::Av1)] {
            let dir = if codec == Codec::Vp9 { "FabricVp9" } else { "FabricAv1" };
            let video = Arc::new(read_video(&media(&format!("{dir}/tests/fixtures/inter.ivf"))).unwrap());
            assert_eq!(video.codec, codec);
            let expected = straight_through(&video);
            let shown: Vec<usize> = (0..video.frames.len()).filter(|i| expected[*i].is_some()).collect();
            assert!(shown.len() > 3, "{name}: {} frames shown", shown.len());
            let mut playback = Playback::new(video.clone());
            for &n in &shown {
                assert!(playback.frame_at(video.frames[n].time).map(|s| s.rgba.clone()).as_ref() == expected[n].as_ref(), "{name} frame {n}");
            }
            let (first, last) = (shown[0], *shown.last().unwrap());
            assert!(playback.frame_at(video.frames[first].time).map(|s| s.rgba.clone()).as_ref() == expected[first].as_ref(), "{name}: back to the start");
            assert!(playback.frame_at(video.frames[last].time).map(|s| s.rgba.clone()).as_ref() == expected[last].as_ref(), "{name}: a jump to the end");
            for container in [format!("FabricMatroska/tests/fixtures/{name}.webm"), format!("FabricMp4/tests/fixtures/{name}.mp4")] {
                let other = read_video(&media(&container)).unwrap_or_else(|e| panic!("{container}: {e}"));
                assert_eq!((other.codec, other.width, other.height), (codec, video.width, video.height), "{container}");
                assert_eq!(other.frames.len(), video.frames.len(), "{container}");
                // (VP9's frames are the same bytes; AV1's lose their temporal delimiters, which these containers drop)
                if codec == Codec::Vp9 {
                    assert!(other.frames.iter().zip(&video.frames).all(|(a, b)| a.data == b.data), "{container}: its frames' bytes");
                }
                assert!(other.frames[0].key, "{container}: starts on a key frame");
                assert!(straight_through(&other) == expected, "{container}: its pictures");
            }
        }
    }

    #[test]
    fn other_formats_are_refused_with_a_reason() {
        assert!(read_video(b"RIFF....").unwrap_err().contains("can't be played"));
    }
}
