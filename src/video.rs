//! Video: a file's first video track read into its compressed frames, each with its time, and a [`Playback`] that
//! gives the picture to show at any moment, decoding forward from where it is, or from the nearest key frame before
//! that moment when it's asked for one behind it or far ahead. VP8, VP9 and AV1 (as turned on), in WebM or Matroska,
//! MP4 or IVF; and with `system-codecs`, H.264 and HEVC by the computer's own decoders, in Matroska or MP4, whose
//! frames may be stored out of the order they're shown (B-frames).

use crate::Codecs;
use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::sync::{Arc, Mutex};

/// One compressed frame: when it's shown, in seconds from the start, and whether decoding can start at it. Its bytes
/// are empty when they're still in the file ([`Video::stored`]): [`Video::frame_data`] gives them either way.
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
    /// Where its frames' bytes are, when they're read from a file as they're needed ([`read_video_file`]).
    pub stored: Option<Stored>,
}

/// A video file on disk whose frames are read as they're needed, so one of any size plays in little memory.
#[derive(Clone, Debug)]
pub struct Stored {
    file: Arc<Mutex<File>>,
    /// Where each frame is in the file, and how long.
    places: Arc<Vec<(u64, usize)>>,
    /// What goes before each frame's bytes (Matroska's header stripping).
    before: Vec<u8>,
}

impl PartialEq for Stored {
    fn eq(&self, other: &Stored) -> bool {
        Arc::ptr_eq(&self.file, &other.file) && self.places == other.places && self.before == other.before
    }
}

/// The most one compressed frame is read from a file: far past any real one's, and a crafted file can't ask for more.
const MOST_FRAME: usize = 256 * 1024 * 1024;

impl Stored {
    /// Frame `index`'s bytes; None when they can't be read (the file was cut short since).
    fn read(&self, index: usize) -> Option<Vec<u8>> {
        let &(at, size) = self.places.get(index)?;
        if size > MOST_FRAME {
            return None;
        }
        let mut file = self.file.lock().ok()?;
        read_at(&mut file, at, size, &self.before)
    }
}

/// `size` bytes of `file` at `at`, after `before`.
pub(crate) fn read_at(file: &mut File, at: u64, size: usize, before: &[u8]) -> Option<Vec<u8>> {
    let mut data = Vec::with_capacity(before.len() + size);
    data.extend_from_slice(before);
    file.seek(SeekFrom::Start(at)).ok()?;
    let read = file.take(size as u64).read_to_end(&mut data).ok()?;
    (read == size).then_some(data)
}

impl Video {
    /// Frame `index`'s compressed bytes, read from its file when they're there; None when it has none, or they can't
    /// be read.
    pub fn frame_data(&self, index: usize) -> Option<Cow<'_, [u8]>> {
        match &self.stored {
            Some(stored) => stored.read(index).map(Cow::Owned),
            None => self.frames.get(index).map(|f| Cow::Borrowed(f.data.as_slice())),
        }
    }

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

/// The first video track of a WebM, Matroska, MP4 or IVF file, when it's one this can decode. The error says why it
/// isn't.
pub fn read_video(bytes: &[u8]) -> Result<Video, String> {
    read_video_in(bytes, &Codecs::computer())
}

/// [`read_video`], H.264 and HEVC checked against `codecs`.
#[doc(hidden)]
pub fn read_video_in(bytes: &[u8], codecs: &Codecs) -> Result<Video, String> {
    if bytes.starts_with(b"DKIF") {
        let read = |at: u64, size: usize| usize::try_from(at).ok().and_then(|at| bytes.get(at..at.checked_add(size)?)).map(<[u8]>::to_vec);
        let (mut video, places) = ivf(read, bytes.len() as u64)?;
        for (frame, (at, size)) in video.frames.iter_mut().zip(places) {
            frame.data = read(at, size).ok_or(CUT_OFF)?;
        }
        return checked(video, codecs);
    }
    #[cfg(feature = "mp4")]
    if crate::is_mp4(bytes) {
        let movie = fabric_mp4::read(bytes).map_err(|e| e.to_string())?;
        let (mut video, track) = mp4(&movie)?;
        // (Each frame's own bytes: a table placing them all on the same bytes is refused, not copied out)
        let data = fabric_mp4::samples_data(bytes, track).ok_or(CUT_OFF)?;
        for (frame, data) in video.frames.iter_mut().zip(data) {
            frame.data = data.to_vec();
        }
        return checked(video, codecs);
    }
    #[cfg(feature = "matroska")]
    if bytes.starts_with(crate::MATROSKA) {
        let file = fabric_matroska::read(bytes).map_err(|e| e.to_string())?;
        let (mut video, track) = matroska(&file)?;
        for (frame, f) in video.frames.iter_mut().zip(file.frames_of(track.number)) {
            frame.data = file.frame_data(bytes, f).ok_or(CUT_OFF)?.into_owned();
        }
        return checked(video, codecs);
    }
    Err(String::from(NOT_PLAYED))
}

/// [`read_video`], from a file on disk, of any size: its frames are read from it as they're needed, never held in
/// memory together, so the file is kept open while the video is.
pub fn read_video_file(file: File) -> Result<Video, String> {
    read_video_file_in(file, &Codecs::computer())
}

/// [`read_video_file`], H.264 and HEVC checked against `codecs`.
#[doc(hidden)]
pub fn read_video_file_in(mut file: File, codecs: &Codecs) -> Result<Video, String> {
    let start = crate::start_of(&mut file)?;
    let len = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let (mut video, places, before) = 'read: {
        if start.starts_with(b"DKIF") {
            let shared = Mutex::new(&mut file);
            let (video, places) = ivf(|at, size| shared.lock().ok().and_then(|mut file| read_at(&mut file, at, size, &[])), len)?;
            break 'read (video, places, Vec::new());
        }
        #[cfg(feature = "mp4")]
        if crate::is_mp4(&start) {
            let movie = fabric_mp4::read_from(&mut file).map_err(|e| e.to_string())?;
            let (video, track) = mp4(&movie)?;
            break 'read (video, track.samples.iter().map(|s| (s.offset, s.size as usize)).collect(), Vec::new());
        }
        #[cfg(feature = "matroska")]
        if start.starts_with(crate::MATROSKA) {
            let read = fabric_matroska::read_from(&mut file).map_err(|e| e.to_string())?;
            let (video, track) = matroska(&read)?;
            break 'read (video, read.frames_of(track.number).map(|f| (f.range.start as u64, f.range.len())).collect(), track.strip.clone());
        }
        return Err(String::from(NOT_PLAYED));
    };
    if places.iter().any(|&(at, size)| at.checked_add(size as u64).is_none_or(|end| end > len)) {
        return Err(String::from(CUT_OFF));
    }
    video.stored = Some(Stored { file: Arc::new(Mutex::new(file)), places: Arc::new(places), before });
    checked(video, codecs)
}

const CUT_OFF: &str = "A video frame is cut off.";
const NOT_PLAYED: &str = "This video's format can't be played yet.";

/// Where each frame is in its file, and how long.
type Places = Vec<(u64, usize)>;

/// An IVF file `len` long, its bytes given by `read`: its video, each frame's bytes left out, and where they are. A
/// 32-byte header (its codec, size and frame rate), then each frame's size and time before it.
fn ivf(read: impl Fn(u64, usize) -> Option<Vec<u8>>, len: u64) -> Result<(Video, Places), String> {
    let header = read(0, 32).ok_or("This IVF file is cut short.")?;
    let u16_at = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    let name = String::from_utf8_lossy(&header[8..12]).to_string();
    let codec = codec_named(&name).ok_or_else(|| format!("This video's format ({name}) can't be played yet."))?;
    let per = f64::from(u32_at(20).max(1)) / f64::from(u32_at(16).max(1));
    let (mut frames, mut places) = (Vec::new(), Vec::new());
    let mut at = u64::from(u16_at(6)).max(32);
    while let Some(head) = read(at, 12) {
        let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let time = u64::from_le_bytes(head[4..12].try_into().unwrap_or_default());
        let start = at + 12;
        if size as u64 > len - start {
            break;
        }
        // (Its first byte says whether it's a key frame)
        let first = read(start, size.min(1)).unwrap_or_default();
        frames.push(VideoFrame { time: time as f64 * per, key: key_by_bytes(codec, &first, frames.len()), data: Vec::new() });
        places.push((start, size));
        at = start + size as u64;
    }
    let duration = frames.last().map_or(0.0, |f| f.time + per);
    let order = order_of(&frames);
    Ok((Video { codec, config: Vec::new(), width: u32::from(u16_at(12)), height: u32::from(u16_at(14)), frames, order, duration, stored: None }, places))
}

/// An MP4 file's first video, each frame's bytes left out (its track's samples, in order).
#[cfg(feature = "mp4")]
fn mp4(movie: &fabric_mp4::Movie) -> Result<(Video, &fabric_mp4::Track), String> {
    let track = movie.first(fabric_mp4::Kind::Video).ok_or(NO_VIDEO)?;
    let name = String::from_utf8_lossy(&track.codec).to_string();
    let codec = codec_named(&name).ok_or_else(|| format!("This video's format ({}) can't be played yet.", name.trim()))?;
    let scale = f64::from(track.timescale.max(1));
    // (Shown from where its edit list starts: B-frames' offset, which ffmpeg and others write there)
    let start = track.start as f64;
    let frames: Vec<VideoFrame> = track.samples.iter().map(|s| VideoFrame { time: (s.time as f64 + f64::from(s.composition) - start) / scale, key: s.sync, data: Vec::new() }).collect();
    let config = [b"av1C", b"avcC", b"hvcC"].iter().find_map(|kind| track.config_of(kind)).map(<[u8]>::to_vec).unwrap_or_default();
    let duration = match track.shown {
        Some(shown) => shown as f64 / f64::from(movie.timescale.max(1)),
        None => (track.duration as f64 - start).max(0.0) / scale,
    };
    let order = order_of(&frames);
    Ok((Video { codec, config, width: u32::from(track.width), height: u32::from(track.height), frames, order, duration, stored: None }, track))
}

/// A Matroska file's first video, each frame's bytes left out (its track's frames, in order).
#[cfg(feature = "matroska")]
fn matroska(file: &fabric_matroska::File) -> Result<(Video, &fabric_matroska::Track), String> {
    let track = file.first(fabric_matroska::Kind::Video).ok_or(NO_VIDEO)?;
    let codec = codec_named(&track.codec).ok_or_else(|| format!("This video's format ({}) can't be played yet.", track.codec))?;
    let frames: Vec<VideoFrame> = file.frames_of(track.number).map(|f| VideoFrame { time: f.time as f64 / 1e9, key: f.key, data: Vec::new() }).collect();
    let step = track.default_duration.map_or(0.0, |d| d as f64 / 1e9);
    let duration = file.duration.map(|d| d / 1e9).unwrap_or_else(|| frames.iter().map(|f| f.time).fold(0.0, f64::max) + step);
    let order = order_of(&frames);
    Ok((Video { codec, config: track.private.clone(), width: track.width as u32, height: track.height as u32, frames, order, duration, stored: None }, track))
}

#[cfg(any(feature = "mp4", feature = "matroska"))]
const NO_VIDEO: &str = "This file has no video.";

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
    /// Pictures whose ranks are below `wanted` aren't to be shown, so they come without their pixels: making those of a
    /// large picture takes longer than decoding it does.
    fn decode(&mut self, index: usize, rank: usize, wanted: usize, frame: &[u8]) -> Vec<Decoded> {
        match self {
            #[cfg(feature = "vp8")]
            Decoder::Vp8(d) => d.decode(frame).ok().flatten().map(|p| (index, p.width, p.height, if rank >= wanted { p.to_rgba() } else { Vec::new() })).into_iter().collect(),
            #[cfg(feature = "vp9")]
            Decoder::Vp9(d) => d.decode(frame).ok().and_then(|mut list| list.pop()).map(|p| (index, p.width, p.height, if rank >= wanted { p.to_rgba() } else { Vec::new() })).into_iter().collect(),
            #[cfg(feature = "av1")]
            Decoder::Av1(d) => d.decode(frame).ok().and_then(|mut list| list.pop()).map(|p| (index, p.width, p.height, if rank >= wanted { p.to_rgba() } else { Vec::new() })).into_iter().collect(),
            #[cfg(feature = "system-codecs")]
            Decoder::System(d) => {
                d.skip_before(wanted as i64);
                system_pictures(d.decode(frame, rank as i64))
            }
            Decoder::None => {
                let _ = (index, rank, wanted, frame);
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

/// How many frames before the one asked for have their pixels made, for the latest to show when it can't be decoded.
const INSTEAD: usize = 3;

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
        // (A few before it too, to show the latest of when it can't be decoded)
        let wanted = target_rank.saturating_sub(INSTEAD);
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
                // (One its file no longer has is passed over, as one that can't be decoded is)
                match self.video.frame_data(index) {
                    Some(data) => self.decoder.decode(index, rank(index), wanted, &data),
                    None => Vec::new(),
                }
            } else if delays && !self.ended {
                self.ended = true;
                self.decoder.finish()
            } else {
                break;
            };
            // (A frame's picture once: after a damaged frame, FFmpeg may tag a later picture with a frame's tag again)
            for (tag, width, height, rgba) in pictures {
                let index = if delays { self.video.order.get(tag).copied().unwrap_or(tag) } else { tag };
                if index < frames && self.came.insert(index) && !rgba.is_empty() {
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
        let at = self.held.iter().enumerate().filter(|(_, s)| rank(s.index) <= target_rank).max_by_key(|(_, s)| rank(s.index)).map(|(at, _)| at);
        let Some(at) = at else {
            // None near it could be decoded: the latest before it that was, passed over without its pixels
            let latest = self.came.iter().copied().filter(|&i| rank(i) < target_rank).max_by_key(|&i| rank(i))?;
            if self.shown.as_ref().is_some_and(|s| s.index == latest) {
                return None;
            }
            let time = self.video.frames.get(latest)?.time;
            return self.frame_at(time);
        };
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
        video.frames.iter().enumerate().map(|(i, f)| decoder.decode(i, i, 0, &f.data).pop().map(|(_, _, _, rgba)| rgba)).collect()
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

    /// A video read from its file has the frames, times and size it has read whole, and plays the same, with none of
    /// its frames' bytes held; and one cut short while it plays passes over the frames it lost.
    #[test]
    fn a_video_on_disk_plays_as_one_in_memory_without_holding_its_frames() {
        for path in ["FabricVp8/tests/fixtures/inter.ivf", "FabricMatroska/tests/fixtures/vp9.webm", "FabricMp4/tests/fixtures/vp9.mp4", "FabricMp4/tests/fixtures/av1.mp4"] {
            let whole = read_video(&media(path)).unwrap();
            let file = File::open(format!("{}/{path}", env!("CARGO_MANIFEST_DIR"))).unwrap();
            let stored = read_video_file(file).unwrap_or_else(|e| panic!("{path}: {e}"));
            assert!(stored.stored.is_some() && stored.frames.iter().all(|f| f.data.is_empty()), "{path}: frames held");
            assert_eq!((stored.codec, stored.width, stored.height, stored.duration, &stored.config, &stored.order), (whole.codec, whole.width, whole.height, whole.duration, &whole.config, &whole.order), "{path}");
            assert_eq!(stored.frames.iter().map(|f| (f.time, f.key)).collect::<Vec<_>>(), whole.frames.iter().map(|f| (f.time, f.key)).collect::<Vec<_>>(), "{path}");
            for (i, frame) in whole.frames.iter().enumerate() {
                assert_eq!(stored.frame_data(i).as_deref(), Some(frame.data.as_slice()), "{path}: frame {i}");
            }
            let end = whole.duration;
            let (mut a, mut b) = (Playback::new(Arc::new(stored)), Playback::new(Arc::new(whole)));
            for time in [0.0, end, end / 2.0] {
                assert!(a.frame_at(time) == b.frame_at(time), "{path} at {time}");
            }
        }
        // Cut short while it's open: what's gone gives nothing, and the last picture there was is shown
        let dir = std::env::temp_dir().join(format!("fabric-media-cut-{}", std::process::id()));
        std::fs::write(&dir, fixture("inter.ivf")).unwrap();
        let video = Arc::new(read_video_file(File::open(&dir).unwrap()).unwrap());
        let places = video.stored.as_ref().unwrap().places.clone();
        File::options().write(true).open(&dir).unwrap().set_len(places[2].0).unwrap();
        assert!(video.frame_data(1).is_some() && video.frame_data(2).is_none());
        assert_eq!(Playback::new(video.clone()).frame_at(video.duration).map(|s| s.index), Some(1));
        // A file cut short before it's read, in the middle of its frames, is refused as one read whole is
        let mp4 = media("FabricMp4/tests/fixtures/vp9.mp4");
        std::fs::write(&dir, &mp4[..mp4.len() - 10]).unwrap();
        assert_eq!(read_video_file(File::open(&dir).unwrap()).is_err(), read_video(&mp4[..mp4.len() - 10]).is_err());
        std::fs::remove_file(&dir).unwrap();
    }

    /// Seeking makes the pixels of only the pictures it may show, not of every frame decoded on the way (249 of them
    /// in a video with a key frame every 8 seconds); one passed over that way is still shown when it's asked for next.
    #[cfg(feature = "system-codecs")]
    #[test]
    fn frames_decoded_on_the_way_to_another_have_no_pixels_made() {
        use fabric_system_codecs::{CodecError, Decoders, Picture, Sound, VideoBackend, VideoCodec, VideoDecoder};
        struct Counting(Arc<Mutex<Vec<i64>>>, i64);
        impl VideoBackend for Counting {
            fn decode(&mut self, frame: &[u8], tag: i64) -> Result<Vec<Picture>, CodecError> {
                let rgba = if tag >= self.1 { frame.to_vec() } else { Vec::new() };
                if !rgba.is_empty() {
                    self.0.lock().unwrap().push(tag);
                }
                Ok(vec![Picture { tag, width: 1, height: 1, rgba }])
            }
            fn finish(&mut self) -> Result<Vec<Picture>, CodecError> {
                Ok(Vec::new())
            }
            fn reset(&mut self) {}
            fn skip_before(&mut self, tag: i64) {
                self.1 = tag;
            }
        }
        struct System(Arc<Mutex<Vec<i64>>>);
        impl Decoders for System {
            fn video(&self, _: VideoCodec, _: &[u8]) -> Result<VideoDecoder, CodecError> {
                Ok(VideoDecoder::from_backend(Box::new(Counting(self.0.clone(), i64::MIN))))
            }
            fn aac(&self, _: &[u8], _: u16, _: &[&[u8]]) -> Result<Sound, CodecError> {
                Err(CodecError::Decode(String::new()))
            }
        }
        let made = Arc::new(Mutex::new(Vec::new()));
        let frames = (0..200u8).map(|n| VideoFrame { time: f64::from(n), key: n == 0, data: vec![n, 1, 2, 3] }).collect();
        let video = Video { codec: Codec::H264, config: Vec::new(), width: 1, height: 1, frames, order: Vec::new(), duration: 200.0, stored: None };
        let mut playback = Playback::new_in(Arc::new(video), Codecs::stand_in(Arc::new(System(made.clone()))));
        for (at, most) in [(150.0, 4), (100.0, 4), (101.0, 1), (199.0, 4)] {
            made.lock().unwrap().clear();
            let shown = playback.frame_at(at).unwrap_or_else(|| panic!("no picture at {at}"));
            assert_eq!((shown.index, shown.rgba[0]), (at as usize, at as u8));
            assert!(made.lock().unwrap().len() <= most, "at {at}: {:?}", made.lock().unwrap());
        }
    }
}
