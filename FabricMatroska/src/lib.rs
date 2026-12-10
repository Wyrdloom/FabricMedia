//! Matroska and WebM files (EBML, RFC 8794; Matroska, RFC 9559) read into their tracks and frames: each track's
//! number, kind, codec ID, codec private data, and what it says of the sound or picture; each frame's track, time
//! (in nanoseconds), whether it's a key frame, and where its bytes are, with laced blocks (Xiph, EBML, fixed) split
//! into their frames and header-stripped tracks given their bytes back. What a frame holds is its codec's.

use std::borrow::Cow;
use std::fmt;
use std::ops::Range;

/// Why a Matroska file couldn't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MatroskaError {
    /// No EBML header at its start, or one for another document type.
    NotMatroska,
    /// An element runs past its parent, or a number can't be read.
    Corrupt(&'static str),
    /// A track's frames are compressed or encrypted in a way this doesn't read (zlib, bzip2, LZO).
    Compressed,
}

impl fmt::Display for MatroskaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MatroskaError::NotMatroska => write!(f, "This isn't a Matroska or WebM file."),
            MatroskaError::Corrupt(what) => write!(f, "The Matroska file is damaged: {what}."),
            MatroskaError::Compressed => write!(f, "The Matroska file's frames are compressed in a way that can't be read yet."),
        }
    }
}

impl std::error::Error for MatroskaError {}

type Result<T> = std::result::Result<T, MatroskaError>;

/// What a track carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Other(u64),
}

/// One track.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub number: u64,
    pub kind: Kind,
    /// `A_FLAC`, `A_VORBIS`, `A_OPUS`, `A_AAC`, `V_VP9`, `V_AV1`, `V_MPEG4/ISO/AVC`, ...
    pub codec: String,
    /// The codec's own setup: FLAC's metadata, Vorbis's three headers (Xiph-laced), Opus's head, AVC's configuration.
    pub private: Vec<u8>,
    /// How long each frame lasts, in nanoseconds, when the track says.
    pub default_duration: Option<u64>,
    /// Nanoseconds of sound the decoder makes before the stream's start (Opus's pre-skip).
    pub codec_delay: u64,
    /// Audio.
    pub sample_rate: f64,
    pub channels: u64,
    pub bit_depth: u64,
    /// Video, in pixels.
    pub width: u64,
    pub height: u64,
    /// Bytes stripped from the start of every frame, given back when the frame is read.
    pub strip: Vec<u8>,
}

/// One frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub track: u64,
    /// When it's shown, in nanoseconds from the segment's start.
    pub time: i64,
    /// How long it lasts, in nanoseconds, when its block says.
    pub duration: Option<u64>,
    pub key: bool,
    /// Nanoseconds of sound to drop from the end of what it decodes to (the last Opus frame's padding).
    pub discard: i64,
    /// Where its bytes are in the file (without what its track stripped).
    pub range: Range<usize>,
}

/// A file's tracks and frames.
#[derive(Clone, Debug, PartialEq)]
pub struct File {
    /// `matroska` or `webm`.
    pub doc_type: String,
    /// The segment's length in nanoseconds, when it says.
    pub duration: Option<f64>,
    pub tracks: Vec<Track>,
    /// Every frame, in the order they're stored.
    pub frames: Vec<Frame>,
}

impl File {
    /// The first track of `kind`.
    pub fn first(&self, kind: Kind) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == kind)
    }

    /// The frames of track `number`, in order.
    pub fn frames_of(&self, number: u64) -> impl Iterator<Item = &Frame> {
        self.frames.iter().filter(move |f| f.track == number)
    }

    /// How many of track `number`'s decoded frames (at `rate` a second) to drop from its end: its blocks' discard
    /// padding (how WebM marks where Vorbis and Opus end, as Ogg's last granule position does).
    pub fn end_padding(&self, number: u64, rate: f64) -> usize {
        let ns: i64 = self.frames_of(number).map(|f| f.discard.max(0)).fold(0, i64::saturating_add);
        (ns as f64 * rate / 1e9).round() as usize
    }

    /// A frame's bytes in `data` (the whole file), with what its track stripped put back.
    pub fn frame_data<'a>(&self, data: &'a [u8], frame: &Frame) -> Option<Cow<'a, [u8]>> {
        let bytes = data.get(frame.range.clone())?;
        match self.tracks.iter().find(|t| t.number == frame.track).filter(|t| !t.strip.is_empty()) {
            Some(track) => Some(Cow::Owned([track.strip.as_slice(), bytes].concat())),
            None => Some(Cow::Borrowed(bytes)),
        }
    }
}

/// The most bytes a track's header stripping may put back before each frame.
const MOST_STRIP: usize = 256;

// Element IDs, as stored (with their length marker)
const EBML: u64 = 0x1A45_DFA3;
const DOC_TYPE: u64 = 0x4282;
const SEGMENT: u64 = 0x1853_8067;
const INFO: u64 = 0x1549_A966;
const TIMESTAMP_SCALE: u64 = 0x2A_D7B1;
const DURATION: u64 = 0x4489;
const TRACKS: u64 = 0x1654_AE6B;
const TRACK_ENTRY: u64 = 0xAE;
const TRACK_NUMBER: u64 = 0xD7;
const TRACK_TYPE: u64 = 0x83;
const CODEC_ID: u64 = 0x86;
const CODEC_PRIVATE: u64 = 0x63A2;
const CODEC_DELAY: u64 = 0x56AA;
const DEFAULT_DURATION: u64 = 0x23_E383;
const AUDIO: u64 = 0xE1;
const SAMPLING_FREQUENCY: u64 = 0xB5;
const CHANNELS: u64 = 0x9F;
const BIT_DEPTH: u64 = 0x6264;
const VIDEO: u64 = 0xE0;
const PIXEL_WIDTH: u64 = 0xB0;
const PIXEL_HEIGHT: u64 = 0xBA;
const CONTENT_ENCODINGS: u64 = 0x6D80;
const CONTENT_ENCODING: u64 = 0x6240;
const CONTENT_COMPRESSION: u64 = 0x5034;
const CONTENT_COMP_ALGO: u64 = 0x4254;
const CONTENT_COMP_SETTINGS: u64 = 0x4255;
const CONTENT_ENCRYPTION: u64 = 0x5035;
const CLUSTER: u64 = 0x1F43_B675;
const CLUSTER_TIMESTAMP: u64 = 0xE7;
const SIMPLE_BLOCK: u64 = 0xA3;
const BLOCK_GROUP: u64 = 0xA0;
const BLOCK: u64 = 0xA1;
const BLOCK_DURATION: u64 = 0x9B;
const REFERENCE_BLOCK: u64 = 0xFB;
const DISCARD_PADDING: u64 = 0x75A2;
/// What a cluster of unknown size may hold; anything else ends it.
const CLUSTER_CHILDREN: [u64; 7] = [CLUSTER_TIMESTAMP, SIMPLE_BLOCK, BLOCK_GROUP, 0xA7, 0xAB, 0x5854, 0xAF];

/// A variable-length number at `data[at..]`: its value (with the length marker kept for IDs, dropped for sizes, all
/// ones being `None`, unknown) and its length.
fn vint(data: &[u8], at: usize, keep_marker: bool) -> Result<(Option<u64>, usize)> {
    let first = *data.get(at).ok_or(MatroskaError::Corrupt("a number is cut off"))?;
    if first == 0 {
        return Err(MatroskaError::Corrupt("a number is longer than 8 bytes"));
    }
    let len = first.leading_zeros() as usize + 1;
    let bytes = data.get(at..at + len).ok_or(MatroskaError::Corrupt("a number is cut off"))?;
    let mut value = if keep_marker { u64::from(first) } else { u64::from(first) & (0xFF >> len) };
    for &b in &bytes[1..] {
        value = (value << 8) | u64::from(b);
    }
    let unknown = !keep_marker && value == (1u64 << (7 * len)) - 1;
    Ok(((!unknown).then_some(value), len))
}

/// One element: its ID, where its contents are, and whether its size was unknown.
#[derive(Clone, Debug)]
struct Element {
    id: u64,
    body: Range<usize>,
    unknown: bool,
}

/// The element at `data[at..end]`. An unknown size runs to `end`.
fn element(data: &[u8], at: usize, end: usize) -> Result<Element> {
    let (id, id_len) = vint(data, at, true)?;
    let (size, size_len) = vint(data, at + id_len, false)?;
    let start = at + id_len + size_len;
    let body_end = match size {
        Some(size) => usize::try_from(size).ok().and_then(|s| start.checked_add(s)).ok_or(MatroskaError::Corrupt("an element is too large"))?,
        None => end,
    };
    if start > end || body_end > end {
        return Err(MatroskaError::Corrupt("an element runs past its parent"));
    }
    Ok(Element { id: id.unwrap_or(0), body: start..body_end, unknown: size.is_none() })
}

/// The elements in `data[range]`, one after another.
fn children(data: &[u8], range: Range<usize>) -> Result<Vec<Element>> {
    let mut out = Vec::new();
    let mut at = range.start;
    while at < range.end {
        let e = element(data, at, range.end)?;
        at = e.body.end;
        out.push(e);
    }
    Ok(out)
}

fn uint(bytes: &[u8]) -> u64 {
    bytes.iter().take(8).fold(0, |v, &b| (v << 8) | u64::from(b))
}

fn int(bytes: &[u8]) -> i64 {
    if bytes.is_empty() {
        return 0;
    }
    let shift = 64 - 8 * bytes.len().min(8);
    ((uint(bytes) << shift) as i64) >> shift
}

fn float(bytes: &[u8]) -> f64 {
    match bytes.len() {
        4 => f64::from(f32::from_be_bytes(bytes.try_into().unwrap_or_default())),
        8 => f64::from_be_bytes(bytes.try_into().unwrap_or_default()),
        _ => 0.0,
    }
}

/// Reads a Matroska or WebM file's tracks and frames.
pub fn read(data: &[u8]) -> Result<File> {
    let header = element(data, 0, data.len()).map_err(|_| MatroskaError::NotMatroska)?;
    if header.id != EBML {
        return Err(MatroskaError::NotMatroska);
    }
    let doc_type = children(data, header.body.clone())?
        .iter()
        .find(|e| e.id == DOC_TYPE)
        .map(|e| String::from_utf8_lossy(&data[e.body.clone()]).trim_end_matches('\0').to_string())
        .unwrap_or_else(|| String::from("matroska"));
    if doc_type != "matroska" && doc_type != "webm" {
        return Err(MatroskaError::NotMatroska);
    }
    let mut file = File { doc_type, duration: None, tracks: Vec::new(), frames: Vec::new() };
    let mut at = header.body.end;
    while at < data.len() {
        let segment = element(data, at, data.len())?;
        at = segment.body.end;
        if segment.id == SEGMENT {
            read_segment(data, segment.body, &mut file)?;
        }
    }
    Ok(file)
}

fn read_segment(data: &[u8], body: Range<usize>, file: &mut File) -> Result<()> {
    let mut scale = 1_000_000u64;
    let mut at = body.start;
    while at < body.end {
        let e = element(data, at, body.end)?;
        let mut next = e.body.end;
        match e.id {
            INFO => {
                let mut duration = None;
                for c in children(data, e.body.clone())? {
                    match c.id {
                        TIMESTAMP_SCALE => scale = uint(&data[c.body]).max(1),
                        DURATION => duration = Some(float(&data[c.body])),
                        _ => {}
                    }
                }
                file.duration = duration.map(|d| d * scale as f64);
            }
            TRACKS => {
                for entry in children(data, e.body.clone())?.into_iter().filter(|c| c.id == TRACK_ENTRY) {
                    file.tracks.push(read_track(data, entry.body)?);
                }
            }
            CLUSTER => next = read_cluster(data, &e, scale, file)?,
            _ => {}
        }
        at = next;
    }
    Ok(())
}

fn read_track(data: &[u8], body: Range<usize>) -> Result<Track> {
    let mut t = Track { number: 0, kind: Kind::Other(0), codec: String::new(), private: Vec::new(), default_duration: None, codec_delay: 0, sample_rate: 8_000.0, channels: 1, bit_depth: 0, width: 0, height: 0, strip: Vec::new() };
    for c in children(data, body)? {
        let bytes = &data[c.body.clone()];
        match c.id {
            TRACK_NUMBER => t.number = uint(bytes),
            TRACK_TYPE => {
                t.kind = match uint(bytes) {
                    1 => Kind::Video,
                    2 => Kind::Audio,
                    n => Kind::Other(n),
                }
            }
            CODEC_ID => t.codec = String::from_utf8_lossy(bytes).trim_end_matches('\0').to_string(),
            CODEC_PRIVATE => t.private = bytes.to_vec(),
            CODEC_DELAY => t.codec_delay = uint(bytes),
            DEFAULT_DURATION => t.default_duration = Some(uint(bytes)),
            AUDIO => {
                for a in children(data, c.body)? {
                    let b = &data[a.body];
                    match a.id {
                        SAMPLING_FREQUENCY => t.sample_rate = float(b),
                        CHANNELS => t.channels = uint(b),
                        BIT_DEPTH => t.bit_depth = uint(b),
                        _ => {}
                    }
                }
            }
            VIDEO => {
                for v in children(data, c.body)? {
                    match v.id {
                        PIXEL_WIDTH => t.width = uint(&data[v.body]),
                        PIXEL_HEIGHT => t.height = uint(&data[v.body]),
                        _ => {}
                    }
                }
            }
            CONTENT_ENCODINGS => t.strip = read_encodings(data, c.body)?,
            _ => {}
        }
    }
    Ok(t)
}

/// What a track's content encodings strip from each frame; other compression, and encryption, aren't read.
fn read_encodings(data: &[u8], body: Range<usize>) -> Result<Vec<u8>> {
    let mut strip = Vec::new();
    for enc in children(data, body)?.into_iter().filter(|e| e.id == CONTENT_ENCODING) {
        for part in children(data, enc.body)? {
            match part.id {
                CONTENT_COMPRESSION => {
                    // (The algorithm is zlib unless it says otherwise; only header stripping, 3, is read)
                    let mut algo = 0;
                    let mut settings = Vec::new();
                    for s in children(data, part.body)? {
                        match s.id {
                            CONTENT_COMP_ALGO => algo = uint(&data[s.body]),
                            CONTENT_COMP_SETTINGS => settings = data[s.body].to_vec(),
                            _ => {}
                        }
                    }
                    if algo != 3 {
                        return Err(MatroskaError::Compressed);
                    }
                    // (Real files strip a few header bytes: one stripping a whole file's worth, put back before every
                    // frame, made hundreds of gigabytes)
                    if settings.len() > MOST_STRIP {
                        return Err(MatroskaError::Corrupt("a track strips more than a frame's header"));
                    }
                    strip = settings;
                }
                CONTENT_ENCRYPTION => return Err(MatroskaError::Compressed),
                _ => {}
            }
        }
    }
    Ok(strip)
}

/// What a block says beyond itself, from its group.
#[derive(Clone, Copy, Default)]
struct Group {
    key: Option<bool>,
    duration: Option<u64>,
    discard: i64,
}

/// A cluster's blocks; returns where the cluster ends (a cluster of unknown size ends at the first element it can't
/// hold).
fn read_cluster(data: &[u8], cluster: &Element, scale: u64, file: &mut File) -> Result<usize> {
    let mut base = 0i64;
    let mut at = cluster.body.start;
    while at < cluster.body.end {
        let e = element(data, at, cluster.body.end)?;
        if cluster.unknown && !CLUSTER_CHILDREN.contains(&e.id) {
            return Ok(at);
        }
        at = e.body.end;
        match e.id {
            CLUSTER_TIMESTAMP => base = uint(&data[e.body]).min(i64::MAX as u64) as i64,
            SIMPLE_BLOCK => read_block(data, e.body, base, scale, Group::default(), file)?,
            BLOCK_GROUP => {
                let (mut block, mut group, mut referenced) = (None, Group::default(), false);
                for c in children(data, e.body)? {
                    match c.id {
                        BLOCK => block = Some(c.body),
                        BLOCK_DURATION => group.duration = Some(uint(&data[c.body]).saturating_mul(scale)),
                        REFERENCE_BLOCK => referenced = true,
                        DISCARD_PADDING => group.discard = int(&data[c.body]),
                        _ => {}
                    }
                }
                group.key = Some(!referenced);
                if let Some(block) = block {
                    read_block(data, block, base, scale, group, file)?;
                }
            }
            _ => {}
        }
    }
    Ok(cluster.body.end)
}

/// A byte of a block, as damage when it's past the block's end.
fn byte(data: &[u8], at: usize, end: usize) -> Result<u8> {
    data.get(at).copied().filter(|_| at < end).ok_or(MatroskaError::Corrupt("a block is cut short"))
}

/// A Xiph-laced size at `*at`: bytes added up while they're 255.
fn xiph_size(data: &[u8], at: &mut usize, end: usize) -> Result<usize> {
    let mut size = 0usize;
    loop {
        let b = byte(data, *at, end)?;
        *at += 1;
        size += usize::from(b);
        if b != 255 {
            return Ok(size);
        }
    }
}

/// One block: its track, time and flags, then its frames (one, or laced).
fn read_block(data: &[u8], body: Range<usize>, base: i64, scale: u64, group: Group, file: &mut File) -> Result<()> {
    let end = body.end;
    let (track, len) = vint(data, body.start, false)?;
    let track = track.ok_or(MatroskaError::Corrupt("a block's track number"))?;
    let mut at = body.start + len;
    let relative = i64::from(i16::from_be_bytes([byte(data, at, end)?, byte(data, at + 1, end)?]));
    let flags = byte(data, at + 2, end)?;
    at += 3;
    // (A SimpleBlock says whether it's a key frame; a Block is one when nothing is referenced)
    let key = group.key.unwrap_or(flags & 0x80 != 0);
    let time = base.saturating_add(relative).saturating_mul(scale.min(i64::MAX as u64) as i64);
    let mut ranges = Vec::new();
    match (flags >> 1) & 3 {
        0 => ranges.push(at..end),
        lacing => {
            let count = usize::from(byte(data, at, end)?) + 1;
            at += 1;
            let mut sizes = Vec::with_capacity(count);
            match lacing {
                // Xiph: each size but the last as a run of bytes, 255 meaning more
                1 => {
                    for _ in 0..count - 1 {
                        sizes.push(xiph_size(data, &mut at, end)? as i64);
                    }
                }
                // Fixed: all the same size
                2 => sizes.resize(count - 1, (end.saturating_sub(at) / count) as i64),
                // EBML: the first size, then each as a signed difference from the one before (none, for one frame)
                _ if count == 1 => {}
                _ => {
                    let (first, len) = vint(data, at, false)?;
                    at += len;
                    let mut size = i64::try_from(first.ok_or(MatroskaError::Corrupt("a laced size"))?).unwrap_or(i64::MAX);
                    sizes.push(size);
                    for _ in 1..count - 1 {
                        let (raw, len) = vint(data, at, false)?;
                        at += len;
                        let raw = i64::try_from(raw.ok_or(MatroskaError::Corrupt("a laced size"))?).unwrap_or(i64::MAX);
                        size = size.saturating_add(raw - ((1i64 << (7 * len - 1)) - 1));
                        sizes.push(size);
                    }
                }
            }
            for size in sizes {
                let size = usize::try_from(size).map_err(|_| MatroskaError::Corrupt("a laced size is negative"))?;
                let frame_end = at.checked_add(size).filter(|e| *e <= end).ok_or(MatroskaError::Corrupt("a laced frame runs past its block"))?;
                ranges.push(at..frame_end);
                at = frame_end;
            }
            ranges.push(at..end);
        }
    }
    let n = ranges.len();
    // (No more frames than the file has bytes: laced frames of nothing, 256 to a 7-byte block, made gigabytes of them)
    if file.frames.len().saturating_add(n) > data.len() {
        return Err(MatroskaError::Corrupt("more frames than the file holds"));
    }
    for (i, range) in ranges.into_iter().enumerate() {
        let last = i + 1 == n;
        file.frames.push(Frame { track, time, duration: if n == 1 { group.duration } else { None }, key, discard: if last { group.discard } else { 0 }, range });
    }
    Ok(())
}

/// Xiph-laced headers (Vorbis's and Theora's CodecPrivate: the count less one, then each size but the last as a
/// run of bytes, 255 meaning more), split into their packets.
pub fn xiph_headers(private: &[u8]) -> Option<Vec<&[u8]>> {
    let count = usize::from(*private.first()?) + 1;
    let mut at = 1;
    let mut sizes = Vec::with_capacity(count);
    for _ in 0..count - 1 {
        sizes.push(xiph_size(private, &mut at, private.len()).ok()?);
    }
    let mut out = Vec::with_capacity(count);
    for size in sizes {
        out.push(private.get(at..at.checked_add(size)?)?);
        at += size;
    }
    out.push(private.get(at..)?);
    Some(out)
}

/// A FLAC track (its CodecPrivate: `fLaC` and the metadata blocks; then a FLAC frame per frame) as a native FLAC
/// stream, for `fabric_flac` to decode.
pub fn flac_stream(file: &File, data: &[u8], track: &Track) -> Option<Vec<u8>> {
    if !track.private.starts_with(b"fLaC") {
        return None;
    }
    let mut out = track.private.clone();
    for f in file.frames_of(track.number) {
        out.extend_from_slice(&file.frame_data(data, f)?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_with_and_without_their_marker() {
        assert_eq!(vint(&[0x81], 0, false).unwrap(), (Some(1), 1));
        assert_eq!(vint(&[0x40, 0x02], 0, false).unwrap(), (Some(2), 2));
        assert_eq!(vint(&[0x1A, 0x45, 0xDF, 0xA3], 0, true).unwrap(), (Some(EBML), 4));
        assert_eq!(vint(&[0xFF], 0, false).unwrap(), (None, 1));
        assert_eq!(vint(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], 0, false).unwrap(), (None, 8));
        assert!(vint(&[0x00], 0, false).is_err() && vint(&[0x40], 0, false).is_err());
        assert_eq!((int(&[0xFF, 0xFE]), int(&[0x01]), uint(&[1, 0])), (-2, 1, 256));
    }

    /// An element of `id` (its bytes as stored) holding `body`.
    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.push(0x01);
        out.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
        out.extend_from_slice(body);
        out
    }

    fn file_with(cluster: Vec<u8>) -> Vec<u8> {
        let mut out = el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"webm"));
        let track = el(&[0xAE], &[el(&[0xD7], &[1]), el(&[0x83], &[2]), el(&[0x86], b"A_TEST")].concat());
        out.extend(el(&[0x18, 0x53, 0x80, 0x67], &[el(&[0x16, 0x54, 0xAE, 0x6B], &track), cluster].concat()));
        out
    }

    #[test]
    fn laced_blocks_split_into_their_frames() {
        // Xiph: three frames of 2, 300 and 1 bytes, at 10 + 5 ms
        let mut xiph = vec![0x81, 0, 5, 0x82, 2, 2, 255, 45];
        xiph.extend([1u8; 2]);
        xiph.extend([2u8; 300]);
        xiph.push(3);
        // EBML: three frames of 3, 1 and 2 bytes (the second size as 1 - 3 = -2, stored as 63 - 2), a key frame
        let mut ebml = vec![0x81, 0, 6, 0x86, 2, 0x83, 0x80 | 61];
        ebml.extend([4, 4, 4, 5, 6, 6]);
        // Fixed: two frames of 2
        let fixed = vec![0x81, 0, 7, 0x04, 1, 7, 7, 8, 8];
        let cluster = el(&[0x1F, 0x43, 0xB6, 0x75], &[el(&[0xE7], &[10]), el(&[0xA3], &xiph), el(&[0xA3], &ebml), el(&[0xA3], &fixed)].concat());
        let data = file_with(cluster);
        let file = read(&data).unwrap();
        assert_eq!((file.doc_type.as_str(), file.tracks[0].codec.as_str(), file.tracks[0].kind), ("webm", "A_TEST", Kind::Audio));
        let frames: Vec<Vec<u8>> = file.frames.iter().map(|f| file.frame_data(&data, f).unwrap().into_owned()).collect();
        assert_eq!(frames.iter().map(Vec::len).collect::<Vec<_>>(), [2, 300, 1, 3, 1, 2, 2, 2]);
        assert_eq!(frames.iter().map(|f| f[0]).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(file.frames.iter().map(|f| f.time / 1_000_000).collect::<Vec<_>>(), [15, 15, 15, 16, 16, 16, 17, 17]);
        assert!(file.frames[3].key && !file.frames[6].key);
    }

    /// A block laced the EBML way with one frame has no sizes: all that follows the count is the frame (its first
    /// bytes were read as a size it doesn't have).
    #[test]
    fn an_ebml_laced_block_of_one_frame_is_all_frame() {
        let cluster = el(&[0x1F, 0x43, 0xB6, 0x75], &el(&[0xA3], &[0x81, 0, 0, 0x06, 0, 0x81, 9, 9]));
        let data = file_with(cluster);
        let file = read(&data).unwrap();
        assert_eq!(file.frames.iter().map(|f| file.frame_data(&data, f).unwrap().into_owned()).collect::<Vec<_>>(), [[0x81, 9, 9]]);
    }

    #[test]
    fn damage_is_an_error_not_a_panic() {
        assert_eq!(read(b"OggS"), Err(MatroskaError::NotMatroska));
        assert_eq!(read(&el(&[0x1A, 0x45, 0xDF, 0xA3], &el(&[0x42, 0x82], b"other"))), Err(MatroskaError::NotMatroska));
        // A block whose laced sizes run past it
        let cluster = el(&[0x1F, 0x43, 0xB6, 0x75], &el(&[0xA3], &[0x81, 0, 0, 0x82, 1, 200, 1]));
        assert!(matches!(read(&file_with(cluster)), Err(MatroskaError::Corrupt(_))));
        let mut cut = file_with(Vec::new());
        cut.truncate(cut.len() - 3);
        assert!(read(&cut).is_err());
        assert_eq!(xiph_headers(&[2, 1, 2, 9, 8, 8, 7]).unwrap(), [&[9][..], &[8, 8], &[7]]);
        // Many empty laced frames: never more frames than the file has bytes (a 1 MB file made 38 M)
        let empty = el(&[0xA3], &[0x81, 0, 0, 0x04, 255]);
        let cluster = el(&[0x1F, 0x43, 0xB6, 0x75], &empty.repeat(64));
        assert!(matches!(read(&file_with(cluster)), Err(MatroskaError::Corrupt(_))));
        // A timestamp near the end of time: no overflow
        let cluster = el(&[0x1F, 0x43, 0xB6, 0x75], &[el(&[0xE7], &[0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]), el(&[0xA3], &[0x81, 0x7F, 0xFF, 0, 9])].concat());
        assert!(read(&file_with(cluster)).is_ok());
        // Header stripping of a few bytes is read; one far larger than a frame's header is refused
        let strip = |n: usize| el(&[0x62, 0x40], &el(&[0x50, 0x34], &[el(&[0x42, 0x54], &[3]), el(&[0x42, 0x55], &vec![7u8; n])].concat()));
        let small = strip(4);
        assert_eq!(read_encodings(&small, 0..small.len()).unwrap(), [7; 4]);
        let large = strip(300);
        assert!(read_encodings(&large, 0..large.len()).is_err());
        assert!(xiph_headers(&[2, 255]).is_none());
    }
}
