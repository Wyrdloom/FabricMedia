//! Video: a file's first video track read into its compressed frames, each with its time, and a [`Playback`] that
//! gives the picture to show at any moment, decoding forward from where it is, or from the nearest key frame before
//! that moment when it's asked for one behind it or far ahead. VP8, VP9 and AV1 (as turned on), in WebM or Matroska,
//! MP4 or IVF; and with `system-codecs`, H.264 and HEVC by the computer's own decoders, in Matroska or MP4, whose
//! frames may be stored out of the order they're shown (B-frames).

use crate::Codecs;
use std::collections::HashSet;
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
    /// H.264 (AVC) and HEVC (H.265), by the computer's own decoders (`system-codecs`).
    H264,
    Hevc,
}

/// A video track: its codec and the setup it needs (AV1's `av1C`, H.264's `avcC`, HEVC's `hvcC`), its picture's size,
/// its frames in the order they're decoded, the order they're shown in when that's another, and how long it lasts.
#[derive(Clone, Debug, PartialEq)]
pub struct Video {
    pub codec: Codec,
    pub config: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub frames: Vec<VideoFrame>,
    /// The frames' indices in the order they're shown, when they're stored out of it (B-frames); empty when they
    /// aren't.
    pub order: Vec<usize>,
    pub duration: f64,
}

impl Video {
    /// The frame shown at `seconds`: the last whose time has come (the first shown, before it).
    pub fn index_at(&self, seconds: f64) -> Option<usize> {
        let frames = &self.frames;
        if self.order.is_empty() {
            let after = frames.partition_point(|f| f.time <= seconds);
            return after.checked_sub(1).or((!frames.is_empty()).then_some(0));
        }
        let after = self.order.partition_point(|&i| frames.get(i).is_some_and(|f| f.time <= seconds));
        after.checked_sub(1).and_then(|k| self.order.get(k)).or(self.order.first()).copied()
    }
}

/// The order frames are shown in, by their times, when it isn't the order they're stored in.
fn order_of(frames: &[VideoFrame]) -> Vec<usize> {
    if frames.windows(2).all(|w| w[0].time <= w[1].time) {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..frames.len()).collect();
    order.sort_by(|&a, &b| frames[a].time.total_cmp(&frames[b].time));
    order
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
/// first only: its frames are told apart by their headers, which the decoder reads (as H.264's and HEVC's would be,
/// which IVF doesn't carry here).
fn key_by_bytes(codec: Codec, frame: &[u8], index: usize) -> bool {
    match codec {
        Codec::Vp8 => vp8_key(frame),
        Codec::Vp9 => vp9_key(frame),
        Codec::Av1 | Codec::H264 | Codec::Hevc => index == 0,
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
        #[cfg(feature = "system-codecs")]
        "V_MPEG4/ISO/AVC" | "avc1" | "avc3" => Some(Codec::H264),
        #[cfg(feature = "system-codecs")]
        "V_MPEGH/ISO/HEVC" | "hvc1" | "hev1" => Some(Codec::Hevc),
        _ => None,
    }
}

/// The computer's own codec for H.264 and HEVC.
#[cfg(feature = "system-codecs")]
fn system_codec(codec: Codec) -> Option<fabric_system_codecs::VideoCodec> {
    match codec {
        Codec::H264 => Some(fabric_system_codecs::VideoCodec::H264),
        Codec::Hevc => Some(fabric_system_codecs::VideoCodec::Hevc),
        _ => None,
    }
}

/// A video read, checked to be one this computer decodes: for H.264 and HEVC, that it has a decoder that takes the
/// stream's setup, or what it needs (FFmpeg's libavcodec on Linux).
fn checked(video: Video, codecs: &Codecs) -> Result<Video, String> {
    #[cfg(feature = "system-codecs")]
    if let Some(codec) = system_codec(video.codec) {
        fabric_system_codecs::VideoDecoder::new_in(codecs.system(), codec, &video.config).map_err(|e| e.to_string())?;
    }
    let _ = codecs;
    Ok(video)
}

/// The first video track of a WebM, Matroska or IVF file, when it's one this can decode (VP8). The error says why it
/// isn't.
pub fn read_video(bytes: &[u8]) -> Result<Video, String> {
    read_video_in(bytes, &Codecs::computer())
}

/// [`read_video`], H.264 and HEVC checked against `codecs`.
#[doc(hidden)]
pub fn read_video_in(bytes: &[u8], codecs: &Codecs) -> Result<Video, String> {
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
        let order = order_of(&frames);
        return checked(Video { codec, config: Vec::new(), width: u32::from(u16_at(12)), height: u32::from(u16_at(14)), frames, order, duration }, codecs);
    }
    #[cfg(feature = "mp4")]
    if bytes.get(4..8).is_some_and(|b| b == b"ftyp" || b == b"moov") {
        let movie = fabric_mp4::read(bytes).map_err(|e| e.to_string())?;
        let track = movie.first(fabric_mp4::Kind::Video).ok_or("This file has no video.")?;
        let name = String::from_utf8_lossy(&track.codec).to_string();
        let codec = codec_named(&name).ok_or_else(|| format!("This video's format ({}) can't be played yet.", name.trim()))?;
        let scale = f64::from(track.timescale.max(1));
        // (Shown from where its edit list starts: B-frames' offset, which ffmpeg and others write there)
        let start = track.start as f64;
        // (Each frame's own bytes: a table placing them all on the same bytes is refused, not copied out)
        let data = fabric_mp4::samples_data(bytes, track).ok_or("A video frame is cut off.")?;
        let frames: Vec<VideoFrame> = track.samples.iter().zip(data).map(|(s, data)| VideoFrame { time: (s.time as f64 + f64::from(s.composition) - start) / scale, key: s.sync, data: data.to_vec() }).collect();
        let config = [b"av1C", b"avcC", b"hvcC"].iter().find_map(|kind| track.config_of(kind)).map(<[u8]>::to_vec).unwrap_or_default();
        let duration = match track.shown {
            Some(shown) => shown as f64 / f64::from(movie.timescale.max(1)),
            None => (track.duration as f64 - start).max(0.0) / scale,
        };
        let order = order_of(&frames);
        return checked(Video { codec, config, width: u32::from(track.width), height: u32::from(track.height), frames, order, duration }, codecs);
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
        let duration = file.duration.map(|d| d / 1e9).unwrap_or_else(|| frames.iter().map(|f| f.time).fold(0.0, f64::max) + step);
        let order = order_of(&frames);
        return checked(Video { codec, config: track.private.clone(), width: track.width as u32, height: track.height as u32, frames, order, duration }, codecs);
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

/// A picture decoded: the frame it's of, its size, and its RGBA.
type Decoded = (usize, usize, usize, Vec<u8>);

/// A decoder for one of the codecs.
enum Decoder {
    #[cfg(feature = "vp8")]
    Vp8(Box<fabric_vp8::Decoder>),
    #[cfg(feature = "vp9")]
    Vp9(Box<fabric_vp9::Decoder>),
    #[cfg(feature = "av1")]
    Av1(Box<fabric_av1::Decoder>),
    /// The computer's own (H.264, HEVC), which may hold frames back to give them in the order they're shown.
    #[cfg(feature = "system-codecs")]
    System(Box<fabric_system_codecs::VideoDecoder>),
    /// None this build decodes.
    None,
}

impl Decoder {
    fn new(video: &Video, codecs: &Codecs) -> Decoder {
        let _ = codecs;
        match video.codec {
            #[cfg(feature = "vp8")]
            Codec::Vp8 => Decoder::Vp8(Box::new(fabric_vp8::Decoder::new())),
            #[cfg(feature = "vp9")]
            Codec::Vp9 => Decoder::Vp9(Box::new(fabric_vp9::Decoder::new())),
            #[cfg(feature = "av1")]
            Codec::Av1 => Decoder::Av1(Box::new(if video.config.is_empty() { fabric_av1::Decoder::new() } else { fabric_av1::Decoder::from_av1c(&video.config).unwrap_or_default() })),
            #[cfg(feature = "system-codecs")]
            Codec::H264 | Codec::Hevc => match system_codec(video.codec).map(|codec| fabric_system_codecs::VideoDecoder::new_in(codecs.system(), codec, &video.config)) {
                Some(Ok(decoder)) => Decoder::System(Box::new(decoder)),
                _ => Decoder::None,
            },
            #[allow(unreachable_patterns)]
            _ => Decoder::None,
        }
    }

    /// Whether it may give a frame's picture after later frames are decoded (it puts them in the order shown).
    fn delays(&self) -> bool {
        #[cfg(feature = "system-codecs")]
        return matches!(self, Decoder::System(_));
        #[cfg(not(feature = "system-codecs"))]
        false
    }

    /// Decodes frame `index`, its place in the order shown `rank`, giving the pictures that came of it (the last it
    /// shows, for Fabric Media's own, by its index; any ready, for the computer's, by their ranks, which they're
    /// tagged with as Media Foundation may hand tags back in increasing order whatever frames they came with).
    fn decode(&mut self, index: usize, rank: usize, frame: &[u8]) -> Vec<Decoded> {
        match self {
            #[cfg(feature = "vp8")]
            Decoder::Vp8(d) => d.decode(frame).ok().flatten().map(|p| (index, p.width, p.height, p.to_rgba())).into_iter().collect(),
            #[cfg(feature = "vp9")]
            Decoder::Vp9(d) => d.decode(frame).ok().and_then(|mut list| list.pop()).map(|p| (index, p.width, p.height, p.to_rgba())).into_iter().collect(),
            #[cfg(feature = "av1")]
            Decoder::Av1(d) => d.decode(frame).ok().and_then(|mut list| list.pop()).map(|p| (index, p.width, p.height, p.to_rgba())).into_iter().collect(),
            #[cfg(feature = "system-codecs")]
            Decoder::System(d) => system_pictures(d.decode(frame, rank as i64)),
            Decoder::None => {
                let _ = (index, rank, frame);
                Vec::new()
            }
        }
    }

    /// The pictures still held back, at the end.
    fn finish(&mut self) -> Vec<Decoded> {
        #[cfg(feature = "system-codecs")]
        if let Decoder::System(d) = self {
            return system_pictures(d.finish());
        }
        Vec::new()
    }

    /// Ready to decode from a key frame.
    fn reset(&mut self, video: &Video, codecs: &Codecs) {
        #[cfg(feature = "system-codecs")]
        if let Decoder::System(d) = self {
            d.reset();
            return;
        }
        *self = Decoder::new(video, codecs);
    }
}

/// The computer's decoder's pictures, each placed by its tag (the frame's place in the order shown).
#[cfg(feature = "system-codecs")]
fn system_pictures(pictures: Result<Vec<fabric_system_codecs::Picture>, fabric_system_codecs::CodecError>) -> Vec<Decoded> {
    pictures.unwrap_or_default().into_iter().filter_map(|p| Some((usize::try_from(p.tag).ok()?, p.width as usize, p.height as usize, p.rgba))).collect()
}

/// Plays a [`Video`]: [`Playback::frame_at`] gives the picture for a moment, decoding only what it must.
pub struct Playback {
    video: Arc<Video>,
    codecs: Codecs,
    decoder: Decoder,
    /// Each frame's place in the order they're shown.
    rank: Vec<usize>,
    /// Whether decoding has started, the key frame it started from, the next frame to decode, and whether the
    /// decoder has given all it held back (the end reached).
    started: bool,
    start: usize,
    next: usize,
    ended: bool,
    /// The frames whose pictures have come since decoding started.
    came: HashSet<usize>,
    /// Pictures that came and may yet be shown: one at most up to the frame last asked for, and any after it.
    held: Vec<Shown>,
    shown: Option<Shown>,
}

/// How far ahead (in frames) decoding on from where it is beats starting again at a key frame.
const DECODE_ON: usize = 90;
/// How many frames past the one asked for the computer's decoder may need before its picture comes: H.264 holds up
/// to 16 back to put them in order, and FFmpeg as many more as it decodes at once on threads of its own (16 at most).
const REORDER: usize = 64;

impl Playback {
    pub fn new(video: Arc<Video>) -> Self {
        Playback::new_in(video, Codecs::computer())
    }

    /// A [`Playback`] whose H.264 and HEVC are decoded by `codecs`.
    #[doc(hidden)]
    pub fn new_in(video: Arc<Video>, codecs: Codecs) -> Self {
        let decoder = Decoder::new(&video, &codecs);
        let mut rank: Vec<usize> = (0..video.frames.len()).collect();
        for (place, &frame) in video.order.iter().enumerate() {
            if let Some(r) = rank.get_mut(frame) {
                *r = place;
            }
        }
        Playback { video, codecs, decoder, rank, started: false, start: 0, next: 0, ended: false, came: HashSet::new(), held: Vec::new(), shown: None }
    }

    pub fn video(&self) -> &Video {
        &self.video
    }

    /// The frame shown at `seconds`: the last one whose time has come.
    pub fn index_at(&self, seconds: f64) -> Option<usize> {
        self.video.index_at(seconds)
    }

    /// The picture to show at `seconds`, or None when it's the one last given (nothing new to draw) or the video
    /// has none. Frames that can't be decoded are passed over.
    pub fn frame_at(&mut self, seconds: f64) -> Option<&Shown> {
        let target = self.index_at(seconds)?;
        if self.shown.as_ref().is_some_and(|s| s.index == target) {
            return None;
        }
        let rank = |i: usize| self.rank.get(i).copied().unwrap_or(i);
        let target_rank = rank(target);
        let held = self.held.iter().any(|s| s.index == target);
        // Decoding on can't reach it when it's before where decoding started, or its picture came and went (one that
        // never came, the decoder having given all it had, couldn't be decoded)
        let behind = !held && (target < self.start || self.came.contains(&target));
        let far = target >= self.next + DECODE_ON;
        if !self.started || behind || far {
            // From the nearest key frame at or before it
            let key = self.video.frames[..=target].iter().rposition(|f| f.key).unwrap_or(0);
            if !self.started || behind || key > self.next {
                self.decoder.reset(&self.video, &self.codecs);
                (self.started, self.start, self.next, self.ended) = (true, key, key, false);
                self.came.clear();
                self.held.clear();
            }
        }
        let delays = self.decoder.delays();
        let frames = self.video.frames.len();
        while !self.held.iter().any(|s| s.index == target) {
            let pictures = if self.next < frames {
                // Fabric Media's own give a frame's picture as it's decoded; the computer's may give it later, but
                // never once a picture after it has come, or long after it
                let passed = self.next > target;
                if passed && (!delays || self.next > target + REORDER || self.held.iter().any(|s| rank(s.index) > target_rank)) {
                    break;
                }
                let index = self.next;
                self.next += 1;
                self.decoder.decode(index, rank(index), &self.video.frames[index].data)
            } else if delays && !self.ended {
                self.ended = true;
                self.decoder.finish()
            } else {
                break;
            };
            // (A frame's picture once: after a damaged frame, FFmpeg may tag a later picture with a frame's tag again)
            for (tag, width, height, rgba) in pictures {
                let index = if delays { self.video.order.get(tag).copied().unwrap_or(tag) } else { tag };
                if index < frames && self.came.insert(index) {
                    self.held.push(Shown { index, width: width as u32, height: height as u32, rgba });
                }
            }
            // (Only the latest picture up to the one asked for may be shown: the rest are let go)
            let latest = self.held.iter().map(|s| rank(s.index)).filter(|r| *r <= target_rank).max();
            if let Some(latest) = latest {
                self.held.retain(|s| rank(s.index) >= latest);
            }
        }
        // Its picture, or the latest before it in the order shown (one that couldn't be decoded is passed over)
        let at = self.held.iter().enumerate().filter(|(_, s)| rank(s.index) <= target_rank).max_by_key(|(_, s)| rank(s.index)).map(|(at, _)| at)?;
        let shown = self.held.remove(at);
        let shown_rank = rank(shown.index);
        self.held.retain(|s| rank(s.index) > shown_rank);
        // (Decoded again from a key frame, the picture showing: nothing new)
        if self.shown.as_ref().is_some_and(|s| s.index == shown.index) {
            return None;
        }
        self.shown = Some(shown);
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
        let mut decoder = Decoder::new(video, &Codecs::computer());
        video.frames.iter().enumerate().map(|(i, f)| decoder.decode(i, i, &f.data).pop().map(|(_, _, _, rgba)| rgba)).collect()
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

    /// An MP4 whose sample table places every frame on the same bytes is damaged, not 200 copies of them.
    #[test]
    fn an_mp4_whose_frames_share_their_bytes_is_damaged() {
        let file = crate::crafted::mp4_of_samples_sharing_bytes(b"vide", b"vp09");
        assert_eq!(fabric_mp4::read(&file).unwrap().tracks[0].samples.len(), 200);
        assert_eq!(read_video(&file).unwrap_err(), "A video frame is cut off.");
    }

    #[test]
    fn other_formats_are_refused_with_a_reason() {
        assert!(read_video(b"RIFF....").unwrap_err().contains("can't be played"));
    }

    /// H.264 and HEVC, by stand-ins for the computer's decoders (`crate::stand_in`: each picture its frame's bytes),
    /// in `fabric_system_codecs`'s files: stored out of the order they're shown (B-frames).
    #[cfg(feature = "system-codecs")]
    mod system {
        use super::*;
        use crate::stand_in::{self, Order};

        fn fixture(name: &str) -> Vec<u8> {
            std::fs::read(format!("{}/FabricSystemCodecs/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
        }

        fn stand_ins(order: Order) -> Codecs {
            Codecs::stand_in(std::sync::Arc::new(stand_in::Decoders::giving(order)))
        }

        /// Every frame's picture, by frame, as the decoder gives them decoding straight through.
        fn pictures(video: &Video, codecs: &Codecs) -> Vec<Option<Vec<u8>>> {
            let mut decoder = fabric_system_codecs::VideoDecoder::new_in(codecs.system(), system_codec(video.codec).unwrap(), &video.config).unwrap();
            let mut out = vec![None; video.frames.len()];
            let mut all: Vec<_> = video.frames.iter().enumerate().flat_map(|(i, f)| decoder.decode(&f.data, i as i64).unwrap_or_default()).collect();
            all.extend(decoder.finish().unwrap());
            for p in all {
                out[p.tag as usize].get_or_insert(p.rgba);
            }
            out
        }

        /// Each moment's frame, in the order they're shown, as decoding straight through gives it: forward, then
        /// back, jumps, and the last (which the decoder gives only at the end); in MP4 and Matroska, the edit list's
        /// offset left off so the first is shown at 0. With a decoder that holds frames back to give them in the
        /// order shown (FFmpeg's, Media Foundation's), and one that gives them at once in the order decoded
        /// (VideoToolbox's).
        #[test]
        fn h264_and_hevc_play_each_moments_frame_in_the_order_shown() {
            for order in [Order::Shown, Order::Decoded] {
                let codecs = stand_ins(order);
                for (file, codec) in [("h264_aac.mp4", Codec::H264), ("h264_aac.mkv", Codec::H264), ("hevc.mp4", Codec::Hevc)] {
                    let video = Arc::new(read_video_in(&fixture(file), &codecs).unwrap_or_else(|e| panic!("{file}: {e}")));
                    assert_eq!((video.codec, video.width, video.height, video.frames.len()), (codec, 96, 72, 20), "{file}");
                    assert_eq!(video.order.len(), 20, "{file}: stored out of the order shown");
                    let times: Vec<f64> = video.order.iter().map(|&i| video.frames[i].time).collect();
                    assert!(times.iter().enumerate().all(|(n, t)| (t - n as f64 / 10.0).abs() < 1e-6), "{file}: {times:?}");
                    assert!((video.duration - 2.0).abs() < 0.05, "{file}: {}", video.duration);
                    let expected = pictures(&video, &codecs);
                    assert!(expected.iter().enumerate().all(|(i, p)| p.as_ref() == Some(&video.frames[i].data)), "{file}: every frame decodes");
                    let mut playback = Playback::new_in(video.clone(), codecs.clone());
                    for (n, &i) in video.order.iter().enumerate() {
                        let shown = playback.frame_at(n as f64 / 10.0 + 0.01).unwrap_or_else(|| panic!("{file} {order:?}: nothing new at {n}")).clone();
                        assert_eq!(shown.index, i, "{file} {order:?}: shown {n}");
                        assert!(Some(&shown.rgba) == expected[i].as_ref(), "{file}: shown {n}'s picture");
                        assert!(playback.frame_at(n as f64 / 10.0 + 0.05).is_none(), "{file}: nothing new within a frame");
                    }
                    for n in [3, 0, 17, 9, 10, 19, 1, 8] {
                        let i = video.order[n];
                        let shown = playback.frame_at(n as f64 / 10.0).unwrap_or_else(|| panic!("{file} {order:?}: nothing at {n}")).clone();
                        assert_eq!(shown.index, i, "{file} {order:?}: shown {n}");
                        assert!(Some(&shown.rgba) == expected[i].as_ref(), "{file}: shown {n}'s picture, after a jump");
                    }
                }
            }
            // Fragmented, as streaming writes it: the same frames
            let codecs = stand_ins(Order::Shown);
            let mp4 = read_video_in(&fixture("h264_aac.mp4"), &codecs).unwrap();
            let fragmented = read_video_in(&fixture("h264_fragmented.mp4"), &codecs).unwrap();
            assert_eq!(fragmented.frames.iter().map(|f| (&f.data, f.key)).collect::<Vec<_>>(), mp4.frames.iter().map(|f| (&f.data, f.key)).collect::<Vec<_>>());
            assert_eq!(fragmented.order, mp4.order);
        }

        /// A frame the decoder can't make a picture of is passed over: the picture before it shows on, and the
        /// frames after it come as decoding straight through gives them.
        #[test]
        fn a_damaged_frame_is_passed_over() {
            for order in [Order::Shown, Order::Decoded] {
                let codecs = stand_ins(order);
                let mut video = read_video_in(&fixture("h264_aac.mp4"), &codecs).unwrap();
                let damaged = video.order[6];
                video.frames[damaged].data = stand_in::DAMAGED.to_vec();
                let expected = pictures(&video, &codecs);
                assert!(expected[damaged].is_none());
                let video = Arc::new(video);
                let mut playback = Playback::new_in(video.clone(), codecs);
                for (n, &i) in video.order.iter().enumerate().take(10) {
                    let shown = playback.frame_at(n as f64 / 10.0 + 0.01).map(|s| (s.index, s.rgba.clone()));
                    if i == damaged {
                        assert!(shown.is_none(), "{order:?}: the frame before it shows on");
                    } else {
                        let (index, rgba) = shown.unwrap_or_else(|| panic!("{order:?}: nothing new at {n}"));
                        assert_eq!(index, i);
                        assert!(Some(&rgba) == expected[i].as_ref(), "{order:?}: shown {n}");
                    }
                }
            }
        }

        /// H.264 is read only when the computer has a decoder that takes it (one is opened to check): when it has
        /// none, or the setup is damaged, `read_video` says why for the app to show, naming the codec.
        #[test]
        fn h264_is_read_only_when_the_computer_decodes_it() {
            let decoders = std::sync::Arc::new(stand_in::Decoders::default());
            let codecs = Codecs::stand_in(decoders.clone());
            let mut video = read_video_in(&fixture("h264_aac.mp4"), &codecs).unwrap();
            assert!(checked(video.clone(), &codecs).is_ok());
            video.config = vec![1, 0, 0, 0, 0xFF, 0xE1, 0, 9];
            assert!(checked(video, &codecs).unwrap_err().contains("H.264"), "a damaged setup is refused, with the codec named");
            decoders.refuse("H.264 needs FFmpeg's libavcodec: install ffmpeg.");
            assert_eq!(read_video_in(&fixture("h264_aac.mp4"), &codecs).unwrap_err(), "H.264 needs FFmpeg's libavcodec: install ffmpeg.");
            // (A video whose decoder is missing plays nothing, rather than failing)
            let video = Arc::new(read_video_in(&fixture("h264_aac.mp4"), &stand_ins(Order::Shown)).unwrap());
            assert!(Playback::new_in(video, codecs).frame_at(0.0).is_none());
        }
    }
}
