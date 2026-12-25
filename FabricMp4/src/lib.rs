//! MP4 and QuickTime (MOV) files (ISO base media, ISO/IEC 14496-12) read into their tracks: each track's kind, codec
//! and codec configuration, its timescale, and every sample's place in the file, size, time and whether it's a sync
//! sample, from the sample tables (`stts`, `ctts`, `stsc`, `stsz`/`stz2`, `stco`/`co64`, `stss`). What a sample holds
//! is its codec's (FLAC, AAC, Opus, H.264, ...). A fragmented file's samples (in `moof` boxes after the movie, as
//! streaming and recording write them, with `mvex`'s defaults) follow those of the tables.
//!
//! [`Mp4Writer`] writes them too: H.264 video and AAC sound, as a recorder makes them.

use std::fmt;
use std::io::{Seek, SeekFrom};

mod writer;
pub use writer::{AudioTrack, Colour, Mp4Writer, VideoTrack};

/// Why an MP4 file couldn't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mp4Error {
    /// No `ftyp`, `moov` or other top-level box at its start.
    NotMp4,
    /// The file has no `moov` (it's cut off before it, or one segment of a stream).
    NoMovie,
    /// A box runs past its parent, or a table holds more than its box.
    Corrupt(&'static str),
}

impl fmt::Display for Mp4Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mp4Error::NotMp4 => write!(f, "This isn't an MP4 or QuickTime file."),
            Mp4Error::NoMovie => write!(f, "The MP4 file has no movie box (it's cut off, or one segment of a stream)."),
            Mp4Error::Corrupt(what) => write!(f, "The MP4 file is damaged: {what}."),
        }
    }
}

impl std::error::Error for Mp4Error {}

type Result<T> = std::result::Result<T, Mp4Error>;

/// What a track carries, from its handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Audio,
    Video,
    Other([u8; 4]),
}

/// One sample (an audio packet, a video frame).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    /// Where it is in the file, and how long.
    pub offset: u64,
    pub size: u32,
    /// When it's decoded, and how long it lasts, in the track's timescale.
    pub time: u64,
    pub duration: u32,
    /// How much later than `time` it's shown (video whose frames are stored out of order).
    pub composition: i32,
    /// Whether decoding can start here (every sample is, when the track has no `stss`).
    pub sync: bool,
}

/// One track.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: u32,
    pub kind: Kind,
    /// The sample entry's type: `fLaC`, `mp4a`, `Opus`, `avc1`, `hvc1`, `vp09`, `av01`, ...
    pub codec: [u8; 4],
    /// The codec's configuration box inside the sample entry (`dfLa`, `esds`, `dOps`, `avcC`, `hvcC`, `vpcC`, `av1C`)
    /// as its type and its contents, when it has one.
    pub config: Option<([u8; 4], Vec<u8>)>,
    /// Units of time per second, for the samples' times.
    pub timescale: u32,
    /// The track's length, in its timescale.
    pub duration: u64,
    /// Where the track starts being shown, in its timescale: the media time of its edit list's first edit that isn't
    /// empty (`elst`), which leaves off an audio encoder's delay or the offset B-frames give video's times; 0 without
    /// one.
    pub start: u64,
    /// How long that edit shows it, in the movie's timescale (an audio encoder's padding at the end left off), when
    /// its edit list says.
    pub shown: Option<u64>,
    /// Audio: the rate and channels the sample entry gives (the codec's own configuration is the one to trust).
    pub sample_rate: f64,
    pub channels: u16,
    /// Video: its size in pixels.
    pub width: u16,
    pub height: u16,
    pub samples: Vec<Sample>,
}

impl Track {
    /// The configuration box of `kind`, when the sample entry has it.
    pub fn config_of(&self, kind: &[u8; 4]) -> Option<&[u8]> {
        self.config.as_ref().filter(|(k, _)| k == kind).map(|(_, c)| c.as_slice())
    }
}

/// A file's tracks, and the movie's own timescale and length.
#[derive(Clone, Debug, PartialEq)]
pub struct Movie {
    /// The `ftyp` brand (`isom`, `mp42`, `qt  `, `M4A `, ...), when there is one.
    pub brand: Option<[u8; 4]>,
    pub timescale: u32,
    pub duration: u64,
    pub tracks: Vec<Track>,
}

impl Movie {
    /// The first track of `kind`.
    pub fn first(&self, kind: Kind) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == kind)
    }
}

/// A box: its type, and its contents (after the header).
struct Atom<'a> {
    kind: [u8; 4],
    body: &'a [u8],
    /// Where the box starts in what it was read from (its header's first byte).
    at: usize,
}

/// The boxes in `data`, one after another.
fn atoms(data: &[u8]) -> Result<Vec<Atom<'_>>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while data.len() - at >= 8 {
        let size32 = u32::from_be_bytes(data[at..at + 4].try_into().unwrap_or_default());
        let kind: [u8; 4] = data[at + 4..at + 8].try_into().unwrap_or_default();
        let (header, size) = match size32 {
            // To the end of its parent
            0 => (8, data.len() - at),
            1 => {
                let large = data.get(at + 8..at + 16).ok_or(Mp4Error::Corrupt("a box's size is cut off"))?;
                let large = u64::from_be_bytes(large.try_into().unwrap_or_default());
                (16, usize::try_from(large).map_err(|_| Mp4Error::Corrupt("a box is too large"))?)
            }
            n => (8, n as usize),
        };
        if size < header || size > data.len() - at {
            return Err(Mp4Error::Corrupt("a box runs past its parent"));
        }
        out.push(Atom { kind, body: &data[at + header..at + size], at });
        at += size;
    }
    Ok(out)
}

/// The first box of `kind` in `data`.
fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Result<Option<&'a [u8]>> {
    Ok(atoms(data)?.into_iter().find(|a| &a.kind == kind).map(|a| a.body))
}

/// Big-endian reads that fail as damage, not a panic.
struct Read<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Read<'a> {
    fn new(data: &'a [u8]) -> Self {
        Read { data, at: 0 }
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let out = self.data.get(self.at..self.at.saturating_add(n)).ok_or(Mp4Error::Corrupt("a box is cut short"))?;
        self.at += n;
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.bytes(2)?.try_into().unwrap_or_default()))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.bytes(4)?.try_into().unwrap_or_default()))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.bytes(8)?.try_into().unwrap_or_default()))
    }

    /// A full box's version (its flags skipped).
    fn version(&mut self) -> Result<u8> {
        let v = self.u8()?;
        self.bytes(3)?;
        Ok(v)
    }

    /// A table's entry count, checked against what's left of its box.
    fn count(&mut self, entry: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n.saturating_mul(entry) > self.data.len() - self.at.min(self.data.len()) {
            return Err(Mp4Error::Corrupt("a table holds more than its box"));
        }
        Ok(n)
    }
}

/// The most samples a track may have: far past any real file's (ten hours of 48 kHz AAC is 1.7 M), and a crafted one
/// can't ask for more.
pub const MOST_SAMPLES: usize = 1 << 24;

/// Takes the file's bytes that `count` samples of `size` each need from `room` (what's left of the file's length for
/// samples whose sizes no table lists one by one): such samples can't be more than the file holds, each at least a
/// byte, or a few bytes of table made hundreds of megabytes of samples, in every track.
fn take_room(room: &mut u64, count: usize, size: u32) -> Result<()> {
    let needed = (count as u64).saturating_mul(u64::from(size.max(1)));
    *room = room.checked_sub(needed).ok_or(Mp4Error::Corrupt("a track has more samples than the file holds"))?;
    Ok(())
}

/// Reads an MP4 or QuickTime file's tracks.
pub fn read(data: &[u8]) -> Result<Movie> {
    movie(&atoms(data).map_err(|_| Mp4Error::NotMp4)?, data.len() as u64)
}

/// The most of a file's index (its `moov` and `moof` boxes) [`read_from`] keeps: ten hours of video and sound take a
/// few tens of megabytes.
const MOST_INDEX: u64 = 512 * 1024 * 1024;

/// [`read`], from a file on disk, of any size: only its index is read, never the sound and pictures it places, which
/// each sample's `offset` and `size` say where to find.
pub fn read_from(file: &mut (impl std::io::Read + Seek)) -> Result<Movie> {
    let unread = |_| Mp4Error::Corrupt("it couldn't be read");
    let len = file.seek(SeekFrom::End(0)).map_err(unread)?;
    let mut kept: Vec<([u8; 4], Vec<u8>, u64)> = Vec::new();
    let (mut at, mut index) = (0u64, 0u64);
    while len - at >= 8 {
        file.seek(SeekFrom::Start(at)).map_err(unread)?;
        let mut head = [0; 8];
        file.read_exact(&mut head).map_err(unread)?;
        let kind = [head[4], head[5], head[6], head[7]];
        let (header, size) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            0 => (8, len - at),
            1 => {
                let mut large = [0; 8];
                file.read_exact(&mut large).map_err(|_| Mp4Error::NotMp4)?;
                (16, u64::from_be_bytes(large))
            }
            n => (8, u64::from(n)),
        };
        if size < header || size > len - at {
            return Err(Mp4Error::NotMp4);
        }
        let mut body = Vec::new();
        if [b"ftyp", b"moov", b"moof"].contains(&&kind) {
            index += size;
            if index > MOST_INDEX {
                return Err(Mp4Error::Corrupt("its index is too large"));
            }
            body = vec![0; (size - header) as usize];
            file.read_exact(&mut body).map_err(unread)?;
        }
        kept.push((kind, body, at));
        at += size;
    }
    let top = kept.iter().map(|(kind, body, at)| Ok(Atom { kind: *kind, body, at: usize::try_from(*at).map_err(|_| Mp4Error::Corrupt("a box is too large"))? })).collect::<Result<Vec<_>>>()?;
    movie(&top, len)
}

/// The tracks of a file `len` long, from its top-level boxes.
fn movie(top: &[Atom<'_>], len: u64) -> Result<Movie> {
    let known: [&[u8; 4]; 10] = [b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot", b"uuid", b"styp", b"sidx"];
    if top.first().is_none_or(|a| !known.contains(&&a.kind)) {
        return Err(Mp4Error::NotMp4);
    }
    let brand = top.iter().find(|a| &a.kind == b"ftyp").and_then(|a| a.body.get(..4)).and_then(|b| b.try_into().ok());
    let moov = top.iter().find(|a| &a.kind == b"moov").ok_or(Mp4Error::NoMovie)?.body;
    let mut timescale = 1;
    let mut duration = 0;
    if let Some(mvhd) = child(moov, b"mvhd")? {
        let mut r = Read::new(mvhd);
        let v = r.version()?;
        r.bytes(if v == 1 { 16 } else { 8 })?;
        timescale = r.u32()?;
        duration = if v == 1 { r.u64()? } else { u64::from(r.u32()?) };
    }
    let mut tracks = Vec::new();
    let mut room = len;
    for trak in atoms(moov)?.into_iter().filter(|a| &a.kind == b"trak") {
        if let Some(track) = read_track(trak.body, &mut room)? {
            tracks.push(track);
        }
    }
    // A fragmented file's samples, in its movie fragments
    let defaults = match child(moov, b"mvex")? {
        Some(mvex) => atoms(mvex)?.into_iter().filter(|a| &a.kind == b"trex").map(|a| trex(a.body)).collect::<Result<Vec<_>>>()?,
        None => Vec::new(),
    };
    for moof in top.iter().filter(|a| &a.kind == b"moof") {
        fragment(moof, &defaults, &mut tracks, &mut room)?;
    }
    for track in &mut tracks {
        let end = track.samples.last().map_or(0, |s| s.time.saturating_add(u64::from(s.duration)));
        track.duration = track.duration.max(end);
    }
    let duration = tracks.iter().map(|t| (u128::from(t.duration) * u128::from(timescale) / u128::from(t.timescale.max(1))).min(u128::from(u64::MAX)) as u64).fold(duration, u64::max);
    Ok(Movie { brand, timescale, duration, tracks })
}

/// A track's defaults for its fragments' samples (`trex`): its id, and each sample's duration, size and flags.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Defaults {
    track: u32,
    duration: u32,
    size: u32,
    flags: u32,
}

fn trex(body: &[u8]) -> Result<Defaults> {
    let mut r = Read::new(body);
    r.version()?;
    let track = r.u32()?;
    r.u32()?;
    Ok(Defaults { track, duration: r.u32()?, size: r.u32()?, flags: r.u32()? })
}

/// Whether a sample's flags (ISO/IEC 14496-12 8.8.3.1) say decoding can start there: it doesn't depend on others
/// (`sample_depends_on` 2), or says nothing of that, and it isn't marked a non-sync sample.
fn flags_sync(flags: u32) -> bool {
    flags & 0x0001_0000 == 0 && (flags >> 24) & 3 != 1
}

/// One movie fragment (`moof`, starting at `moof.at` in the file): each track fragment's runs of samples added to
/// its track, after those it has.
fn fragment(moof: &Atom<'_>, defaults: &[Defaults], tracks: &mut [Track], room: &mut u64) -> Result<()> {
    let moof_at = moof.at as u64;
    // (Where the last track fragment's data ended: the next one's starts there, unless it says otherwise)
    let mut data_end = moof_at;
    for (index, traf) in atoms(moof.body)?.into_iter().filter(|a| &a.kind == b"traf").enumerate() {
        let Some(tfhd) = child(traf.body, b"tfhd")? else { continue };
        let mut r = Read::new(tfhd);
        r.u8()?;
        let f = r.bytes(3)?;
        let tf = u32::from_be_bytes([0, f[0], f[1], f[2]]);
        let id = r.u32()?;
        let mut d = defaults.iter().find(|d| d.track == id).copied().unwrap_or_default();
        let explicit_base = if tf & 0x01 != 0 { Some(r.u64()?) } else { None };
        if tf & 0x02 != 0 {
            r.u32()?;
        }
        if tf & 0x08 != 0 {
            d.duration = r.u32()?;
        }
        if tf & 0x10 != 0 {
            d.size = r.u32()?;
        }
        if tf & 0x20 != 0 {
            d.flags = r.u32()?;
        }
        // Offsets count from the fragment's own start (default-base-is-moof, or its first track fragment), else from
        // where the one before's data ended
        let base = explicit_base.unwrap_or(if tf & 0x0002_0000 != 0 || index == 0 { moof_at } else { data_end });
        let Some(track) = tracks.iter_mut().find(|t| t.id == id) else { continue };
        let mut time = track.samples.last().map_or(0, |s| s.time.saturating_add(u64::from(s.duration)));
        if let Some(tfdt) = child(traf.body, b"tfdt")? {
            let mut r = Read::new(tfdt);
            time = if r.version()? == 1 { r.u64()? } else { u64::from(r.u32()?) };
        }
        let mut next = base;
        for trun in atoms(traf.body)?.into_iter().filter(|a| &a.kind == b"trun") {
            let mut r = Read::new(trun.body);
            let version = r.u8()?;
            let f = r.bytes(3)?;
            let rf = u32::from_be_bytes([0, f[0], f[1], f[2]]);
            let per = [0x100, 0x200, 0x400, 0x800].iter().filter(|bit| rf & **bit != 0).count() * 4;
            let count = r.count(per)?;
            if rf & 0x01 != 0 {
                let offset = i64::from(i32::from_be_bytes(r.u32()?.to_be_bytes()));
                next = base.checked_add_signed(offset).ok_or(Mp4Error::Corrupt("a run's data is before its file"))?;
            }
            let first_flags = if rf & 0x04 != 0 { Some(r.u32()?) } else { None };
            // (A run with no per-sample fields takes no room, so its count is checked against the most a track has,
            // and against the file's length)
            if count > MOST_SAMPLES.saturating_sub(track.samples.len()) {
                return Err(Mp4Error::Corrupt("a fragment has more samples than a track can"));
            }
            if per == 0 {
                take_room(room, count, d.size)?;
            }
            track.samples.reserve(count);
            for i in 0..count {
                let duration = if rf & 0x100 != 0 { r.u32()? } else { d.duration };
                let size = if rf & 0x200 != 0 { r.u32()? } else { d.size };
                let flags = if rf & 0x400 != 0 { r.u32()? } else if i == 0 { first_flags.unwrap_or(d.flags) } else { d.flags };
                let composition = if rf & 0x800 != 0 {
                    let raw = r.u32()?;
                    if version == 0 { raw as i32 } else { i32::from_be_bytes(raw.to_be_bytes()) }
                } else {
                    0
                };
                track.samples.push(Sample { offset: next, size, time, duration, composition, sync: flags_sync(flags) });
                next = next.saturating_add(u64::from(size));
                time = time.saturating_add(u64::from(duration));
            }
        }
        data_end = next;
    }
    Ok(())
}

/// The media time an edit list (`elst`) starts showing at, and for how long (in the movie's timescale, when it
/// says): its first edit that isn't empty (an empty one's media time is -1); 0 when every edit is.
fn edit(elst: &[u8]) -> Result<(u64, Option<u64>)> {
    let mut r = Read::new(elst);
    let v = r.version()?;
    let count = r.u32()?;
    for _ in 0..count {
        let (length, media_time) = if v == 1 {
            (r.u64()?, i64::from_be_bytes(r.u64()?.to_be_bytes()))
        } else {
            (u64::from(r.u32()?), i64::from(i32::from_be_bytes(r.u32()?.to_be_bytes())))
        };
        r.bytes(4)?;
        if media_time >= 0 {
            return Ok((media_time as u64, (length > 0).then_some(length)));
        }
    }
    Ok((0, None))
}

/// One `trak`, or `None` when it has no media.
fn read_track(trak: &[u8], room: &mut u64) -> Result<Option<Track>> {
    let mut id = 0;
    if let Some(tkhd) = child(trak, b"tkhd")? {
        let mut r = Read::new(tkhd);
        let v = r.version()?;
        r.bytes(if v == 1 { 16 } else { 8 })?;
        id = r.u32()?;
    }
    let Some(mdia) = child(trak, b"mdia")? else { return Ok(None) };
    let (mut timescale, mut duration) = (1, 0);
    if let Some(mdhd) = child(mdia, b"mdhd")? {
        let mut r = Read::new(mdhd);
        let v = r.version()?;
        r.bytes(if v == 1 { 16 } else { 8 })?;
        timescale = r.u32()?.max(1);
        duration = if v == 1 { r.u64()? } else { u64::from(r.u32()?) };
    }
    let kind = match child(mdia, b"hdlr")? {
        Some(hdlr) => {
            let mut r = Read::new(hdlr);
            r.version()?;
            r.bytes(4)?;
            match r.bytes(4)? {
                b"soun" => Kind::Audio,
                b"vide" => Kind::Video,
                other => Kind::Other(other.try_into().unwrap_or_default()),
            }
        }
        None => Kind::Other(*b"    "),
    };
    let Some(stbl) = child(mdia, b"minf")?.map(|minf| child(minf, b"stbl")).transpose()?.flatten() else { return Ok(None) };
    let (start, shown) = child(trak, b"edts")?.map(|edts| child(edts, b"elst")).transpose()?.flatten().map(edit).transpose()?.unwrap_or((0, None));
    let mut track = Track { id, kind, codec: [0; 4], config: None, timescale, duration, start, shown, sample_rate: 0.0, channels: 0, width: 0, height: 0, samples: Vec::new() };
    if let Some(stsd) = child(stbl, b"stsd")? {
        read_entry(&mut track, stsd)?;
    }
    track.samples = samples(stbl, room)?;
    Ok(Some(track))
}

/// The first sample entry of `stsd`: its codec, what it says of the sound or picture, and its configuration box.
fn read_entry(track: &mut Track, stsd: &[u8]) -> Result<()> {
    let mut r = Read::new(stsd);
    r.version()?;
    if r.u32()? == 0 {
        return Ok(());
    }
    let Some(entry) = atoms(&stsd[8..])?.into_iter().next() else { return Ok(()) };
    track.codec = entry.kind;
    let body = entry.body;
    let mut r = Read::new(body);
    // (Six reserved bytes and the data reference index)
    r.bytes(8)?;
    let children = match track.kind {
        Kind::Audio => {
            let version = r.u16()?;
            r.bytes(6)?;
            track.channels = r.u16()?;
            r.bytes(6)?;
            track.sample_rate = f64::from(r.u32()?) / 65_536.0;
            match version {
                // QuickTime's sound description, version 1: four more fields
                1 => {
                    r.bytes(16)?;
                }
                // Version 2: the rate as a float, and the channels as a whole word
                2 => {
                    r.bytes(4)?;
                    track.sample_rate = f64::from_bits(r.u64()?);
                    track.channels = u16::try_from(r.u32()?).unwrap_or(u16::MAX);
                    r.bytes(20)?;
                }
                _ => {}
            }
            &body[r.at..]
        }
        Kind::Video => {
            r.bytes(16)?;
            track.width = r.u16()?;
            track.height = r.u16()?;
            r.bytes(50)?;
            &body[r.at..]
        }
        Kind::Other(_) => &[][..],
    };
    track.config = config(children)?;
    Ok(())
}

/// The codec configuration among a sample entry's boxes (QuickTime keeps `esds` inside a `wave`).
fn config(children: &[u8]) -> Result<Option<([u8; 4], Vec<u8>)>> {
    const CONFIGS: [&[u8; 4]; 9] = [b"dfLa", b"esds", b"dOps", b"avcC", b"hvcC", b"vpcC", b"av1C", b"alac", b"dac3"];
    let among = |boxes: &[Atom<'_>]| boxes.iter().find(|a| CONFIGS.contains(&&a.kind)).map(|a| (a.kind, a.body.to_vec()));
    // (A sample entry may end with padding that isn't a box)
    let Ok(found) = atoms(children) else { return Ok(None) };
    if let Some(config) = among(&found) {
        return Ok(Some(config));
    }
    // (A `wave`'s own boxes only: one `wave` inside another, a hundred thousand deep, used up the stack)
    for a in found.iter().filter(|a| &a.kind == b"wave") {
        if let Some(config) = atoms(a.body).ok().and_then(|inner| among(&inner)) {
            return Ok(Some(config));
        }
    }
    Ok(None)
}

/// Every sample of a track, from its sample tables; `room` is what's left of the file's length for samples whose
/// sizes aren't listed one by one.
fn samples(stbl: &[u8], room: &mut u64) -> Result<Vec<Sample>> {
    // Sizes: one for every sample, or each its own
    let sizes: Vec<u32> = if let Some(stsz) = child(stbl, b"stsz")? {
        let mut r = Read::new(stsz);
        r.version()?;
        let fixed = r.u32()?;
        if fixed != 0 {
            let n = r.u32()? as usize;
            if n > MOST_SAMPLES {
                return Err(Mp4Error::Corrupt("the sample count is out of reach"));
            }
            take_room(room, n, fixed)?;
            vec![fixed; n]
        } else {
            let n = r.count(4)?;
            (0..n).map(|_| r.u32()).collect::<Result<_>>()?
        }
    } else if let Some(stz2) = child(stbl, b"stz2")? {
        let mut r = Read::new(stz2);
        r.version()?;
        r.bytes(3)?;
        let bits = r.u8()?;
        let n = (r.u32()? as usize).min(MOST_SAMPLES);
        let bytes = r.bytes((n * usize::from(bits)).div_ceil(8))?;
        (0..n)
            .map(|i| match bits {
                4 => Ok(u32::from(if i % 2 == 0 { bytes[i / 2] >> 4 } else { bytes[i / 2] & 15 })),
                8 => Ok(u32::from(bytes[i])),
                16 => Ok(u32::from(u16::from_be_bytes([bytes[i * 2], bytes[i * 2 + 1]]))),
                _ => Err(Mp4Error::Corrupt("compact sample sizes of an unknown width")),
            })
            .collect::<Result<_>>()?
    } else {
        return Ok(Vec::new());
    };
    let n = sizes.len();
    // Chunk offsets
    let chunks: Vec<u64> = if let Some(stco) = child(stbl, b"stco")? {
        let mut r = Read::new(stco);
        r.version()?;
        let c = r.count(4)?;
        (0..c).map(|_| r.u32().map(u64::from)).collect::<Result<_>>()?
    } else if let Some(co64) = child(stbl, b"co64")? {
        let mut r = Read::new(co64);
        r.version()?;
        let c = r.count(8)?;
        (0..c).map(|_| r.u64()).collect::<Result<_>>()?
    } else {
        return Err(Mp4Error::Corrupt("a track's samples have no chunk offsets"));
    };
    // Samples per chunk, in runs from a first chunk (counted from 1)
    let mut runs = Vec::new();
    if let Some(stsc) = child(stbl, b"stsc")? {
        let mut r = Read::new(stsc);
        r.version()?;
        let c = r.count(12)?;
        for _ in 0..c {
            let (first, per, _) = (r.u32()?, r.u32()?, r.u32()?);
            runs.push((first.max(1) as usize - 1, per as usize));
        }
    }
    let mut out = Vec::with_capacity(n.min(MOST_SAMPLES));
    let mut sample = 0;
    // (The runs walked in step with the chunks, sorted by their first chunk: looking each chunk's up from the end took
    // chunks × runs steps, minutes for a crafted file)
    runs.sort_by_key(|(first, _)| *first);
    let mut run = 0;
    let mut per = 0;
    'chunks: for (c, &start) in chunks.iter().enumerate() {
        while run < runs.len() && runs[run].0 <= c {
            per = runs[run].1;
            run += 1;
        }
        let mut offset = start;
        for _ in 0..per {
            if sample == n {
                break 'chunks;
            }
            out.push(Sample { offset, size: sizes[sample], time: 0, duration: 0, composition: 0, sync: true });
            offset = offset.saturating_add(u64::from(sizes[sample]));
            sample += 1;
        }
    }
    // Times: runs of samples of the same length
    if let Some(stts) = child(stbl, b"stts")? {
        let mut r = Read::new(stts);
        r.version()?;
        let c = r.count(8)?;
        let (mut i, mut time) = (0usize, 0u64);
        for _ in 0..c {
            let (count, delta) = (r.u32()?, r.u32()?);
            for _ in 0..count {
                let Some(s) = out.get_mut(i) else { break };
                (s.time, s.duration) = (time, delta);
                time = time.saturating_add(u64::from(delta));
                i += 1;
            }
        }
    }
    if let Some(ctts) = child(stbl, b"ctts")? {
        let mut r = Read::new(ctts);
        let v = r.version()?;
        let c = r.count(8)?;
        let mut i = 0usize;
        for _ in 0..c {
            let count = r.u32()?;
            let raw = r.u32()?;
            // (Version 0 offsets are unsigned, but writers put negative ones there too)
            let offset = if v == 0 { raw as i32 } else { i32::from_be_bytes(raw.to_be_bytes()) };
            for _ in 0..count {
                let Some(s) = out.get_mut(i) else { break };
                s.composition = offset;
                i += 1;
            }
        }
    }
    if let Some(stss) = child(stbl, b"stss")? {
        let mut r = Read::new(stss);
        r.version()?;
        let c = r.count(4)?;
        out.iter_mut().for_each(|s| s.sync = false);
        for _ in 0..c {
            if let Some(s) = (r.u32()? as usize).checked_sub(1).and_then(|i| out.get_mut(i)) {
                s.sync = true;
            }
        }
    }
    Ok(out)
}

/// What an `esds` box describes (MPEG-4 Systems' ES descriptor): the codec, by its object type (0x40 AAC, 0x6B MP3,
/// 0x69 MPEG-2 audio, ...), and its decoder-specific setup (AAC's AudioSpecificConfig).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EsDescriptor {
    pub object_type: u8,
    pub specific: Vec<u8>,
}

/// One descriptor at `data[*at..]`: its tag and contents (its size in up to four bytes of seven bits).
fn descriptor<'a>(data: &'a [u8], at: &mut usize) -> Option<(u8, &'a [u8])> {
    let tag = *data.get(*at)?;
    *at += 1;
    let mut size = 0usize;
    for _ in 0..4 {
        let b = *data.get(*at)?;
        *at += 1;
        size = (size << 7) | usize::from(b & 0x7f);
        if b & 0x80 == 0 {
            break;
        }
    }
    let body = data.get(*at..at.checked_add(size)?)?;
    *at += size;
    Some((tag, body))
}

/// Reads an `esds` box's contents (as [`Track::config_of`] gives them).
pub fn es_descriptor(esds: &[u8]) -> Option<EsDescriptor> {
    let mut at = 4;
    let (tag, es) = descriptor(esds, &mut at)?;
    if tag != 3 {
        return None;
    }
    let flags = *es.get(2)?;
    let mut at = 3 + if flags & 0x80 != 0 { 2 } else { 0 };
    if flags & 0x40 != 0 {
        at += 1 + usize::from(*es.get(at)?);
    }
    if flags & 0x20 != 0 {
        at += 2;
    }
    let (tag, config) = descriptor(es, &mut at)?;
    if tag != 4 {
        return None;
    }
    let object_type = *config.first()?;
    let mut at = 13;
    let specific = match descriptor(config, &mut at) {
        Some((5, info)) => info.to_vec(),
        _ => Vec::new(),
    };
    Some(EsDescriptor { object_type, specific })
}

/// A sample's bytes in `data` (the whole file), when they're all there.
pub fn sample_data<'a>(data: &'a [u8], sample: &Sample) -> Option<&'a [u8]> {
    let start = usize::try_from(sample.offset).ok()?;
    data.get(start..start.checked_add(sample.size as usize)?)
}

/// Every sample's bytes of `track` in `data` (the whole file), in order, when they're all there and are no more
/// together than the file is long: a real file's samples each have their own bytes, and a crafted one, its table
/// placing thousands of samples on the same megabyte, is refused rather than copied out as gigabytes.
pub fn samples_data<'a>(data: &'a [u8], track: &Track) -> Option<Vec<&'a [u8]>> {
    let mut left = data.len();
    track
        .samples
        .iter()
        .map(|s| {
            let bytes = sample_data(data, s)?;
            left = left.checked_sub(bytes.len())?;
            Some(bytes)
        })
        .collect()
}

/// A FLAC track (its `dfLa`: a full box of FLAC's metadata blocks, then a FLAC frame per sample) as a native FLAC
/// stream, for `fabric_flac` to decode.
pub fn flac_stream(data: &[u8], track: &Track) -> Option<Vec<u8>> {
    let dfla = track.config_of(b"dfLa")?;
    let mut out = b"fLaC".to_vec();
    out.extend_from_slice(dfla.get(4..)?);
    for s in samples_data(data, track)? {
        out.extend_from_slice(s);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn full(kind: &[u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
        let mut b = vec![version, 0, 0, 0];
        b.extend_from_slice(body);
        atom(kind, &b)
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// A sample table's samples, in a file long enough for any.
    fn samples_of(stbl: &[u8]) -> Result<Vec<Sample>> {
        samples(stbl, &mut { u64::MAX })
    }

    /// A file of one video track (id 1) with empty tables, then `rest` (movie fragments).
    fn fragmented(mvex: &[u8], rest: &[u8]) -> Vec<u8> {
        let stbl = [full(b"stsd", 0, &words(&[0])), full(b"stsz", 0, &words(&[0, 0])), full(b"stco", 0, &words(&[0]))].concat();
        let minf = atom(b"minf", &atom(b"stbl", &stbl));
        let mdia = [full(b"mdhd", 0, &words(&[0, 0, 1000, 0, 0])), full(b"hdlr", 0, &[0, 0, 0, 0, b'v', b'i', b'd', b'e']), minf].concat();
        let trak = [full(b"tkhd", 0, &words(&[0, 0, 1])), atom(b"mdia", &mdia)].concat();
        let moov = atom(b"moov", &[full(b"mvhd", 0, &words(&[0, 0, 1000, 0])), atom(b"trak", &trak), mvex.to_vec()].concat());
        [atom(b"ftyp", b"isom"), moov, rest.to_vec()].concat()
    }

    /// Samples all of one size, a million of them in one chunk of a file a thousand bytes long, are refused: they
    /// can't be there, and a few bytes of table in each of many tracks made gigabytes of them. Every track's count
    /// against the same file.
    #[test]
    fn more_samples_of_one_size_than_the_file_holds_are_refused() {
        let table = |count: u32| [full(b"stsz", 0, &words(&[1, count])), full(b"stco", 0, &words(&[1, 0])), full(b"stsc", 0, &words(&[1, 1, u32::MAX, 1]))].concat();
        assert!(matches!(samples(&table(1 << 20), &mut 1000), Err(Mp4Error::Corrupt(_))));
        let mut room = 1500;
        assert_eq!(samples(&table(1000), &mut room).map(|s| s.len()), Ok(1000), "as many as the file has bytes");
        assert!(samples(&table(1000), &mut room).is_err(), "a second track's, with the first's, are more than it has");
    }

    /// A fragment's run of a million samples with nothing said of each (no sizes, no times), in a file of a few
    /// hundred bytes, is refused.
    #[test]
    fn a_fragments_run_of_more_samples_than_the_file_holds_is_refused() {
        let run = |count: u32| {
            let traf = [atom(b"tfhd", &[vec![0, 2, 0, 0], words(&[1])].concat()), atom(b"trun", &[vec![0, 0, 0, 0], words(&[count])].concat())].concat();
            atom(b"moof", &atom(b"traf", &traf))
        };
        assert_eq!(read(&fragmented(&[], &run(100))).map(|m| m.tracks[0].samples.len()), Ok(100));
        assert!(matches!(read(&fragmented(&[], &run(1 << 20))), Err(Mp4Error::Corrupt(_))));
    }

    /// A `wave` inside a `wave`, a hundred thousand deep, is looked into one deep and no further (it used up the
    /// stack, which ends the program).
    #[test]
    fn boxes_nested_without_end_in_a_sample_entry_are_not_followed() {
        let depth = 100_000u32;
        let nested: Vec<u8> = (0..depth).flat_map(|level| [((depth - level) * 8).to_be_bytes(), *b"wave"].concat()).collect();
        assert_eq!(config(&nested), Ok(None));
        // (QuickTime's one `wave` is still read)
        let esds = atom(b"esds", &[1, 2, 3]);
        assert_eq!(config(&atom(b"wave", &esds)), Ok(Some((*b"esds", vec![1, 2, 3]))));
    }

    /// A table placing a thousand samples on the same thousand bytes is refused when their bytes are asked for
    /// together, rather than copied out a thousand times over.
    #[test]
    fn samples_sharing_the_same_bytes_are_refused() {
        let data = vec![7u8; 1100];
        let sample = |offset: u64, size: u32| Sample { offset, size, time: 0, duration: 0, composition: 0, sync: true };
        let mut track = Track { id: 1, kind: Kind::Audio, codec: *b"fLaC", config: Some((*b"dfLa", vec![0; 8])), timescale: 1, duration: 0, start: 0, shown: None, sample_rate: 0.0, channels: 0, width: 0, height: 0, samples: (0..11).map(|i| sample(i * 100, 100)).collect() };
        assert_eq!(samples_data(&data, &track).map(|s| s.len()), Some(11), "each its own bytes");
        assert_eq!(flac_stream(&data, &track).map(|s| s.len()), Some(4 + 4 + 1100));
        track.samples = (0..1000).map(|_| sample(0, 1000)).collect();
        assert_eq!(samples_data(&data, &track), None);
        assert_eq!(flac_stream(&data, &track), None);
    }

    #[test]
    fn sample_tables_give_each_samples_place_time_and_sync() {
        // Five samples in two chunks (3, then 2), lengths 10/10/10/20/20, the 1st and 4th sync, the 2nd shown late
        let stbl = [
            full(b"stsz", 0, &words(&[0, 5, 1, 2, 3, 4, 5])),
            full(b"stco", 0, &words(&[2, 100, 500])),
            full(b"stsc", 0, &words(&[2, 1, 3, 1, 2, 2, 1])),
            full(b"stts", 0, &words(&[2, 3, 10, 2, 20])),
            full(b"ctts", 1, &words(&[5, 1, 0, 1, 7, 1, 0, 1, 0xFFFF_FFFF, 1, 0])),
            full(b"stss", 0, &words(&[2, 1, 4])),
        ]
        .concat();
        let s = samples_of(&stbl).unwrap();
        assert_eq!(s.iter().map(|s| (s.offset, s.size)).collect::<Vec<_>>(), [(100, 1), (101, 2), (103, 3), (500, 4), (504, 5)]);
        assert_eq!(s.iter().map(|s| (s.time, s.duration)).collect::<Vec<_>>(), [(0, 10), (10, 10), (20, 10), (30, 20), (50, 20)]);
        assert_eq!(s.iter().map(|s| s.composition).collect::<Vec<_>>(), [0, 7, 0, -1, 0]);
        assert_eq!(s.iter().map(|s| s.sync).collect::<Vec<_>>(), [true, false, false, true, false]);
    }

    /// An edit list starts the track at its first edit that isn't empty, as an encoder's delay and B-frames' offset are
    /// written; versions 0 and 1 alike.
    #[test]
    fn an_edit_list_says_where_the_track_starts() {
        let empty_then_2048 = full(b"elst", 0, &words(&[2, 500, 0xFFFF_FFFF, 0x0001_0000, 88_200, 2048, 0x0001_0000]));
        assert_eq!(edit(&empty_then_2048[8..]).unwrap(), (2048, Some(88_200)));
        let v1 = full(b"elst", 1, &[words(&[1, 0, 1000, 0, 1024]), vec![0, 1, 0, 0]].concat());
        assert_eq!(edit(&v1[8..]).unwrap(), (1024, Some(1000)));
        assert_eq!(edit(&full(b"elst", 0, &words(&[1, 0, 7, 0x0001_0000]))[8..]).unwrap(), (7, None), "a length of 0 (fragmented files)");
        assert_eq!(edit(&full(b"elst", 0, &words(&[0]))[8..]).unwrap(), (0, None));
        assert!(edit(&full(b"elst", 0, &words(&[1, 5]))[8..]).is_err(), "cut short");
    }

    /// A run with no per-sample fields, claiming 4 billion samples in a few bytes, is refused (it asked for 137 GB).
    #[test]
    fn a_fragment_claiming_billions_of_samples_is_refused() {
        let stbl = [full(b"stsd", 0, &words(&[0])), full(b"stsz", 0, &words(&[0, 0])), full(b"stco", 0, &words(&[0]))].concat();
        let minf = atom(b"minf", &atom(b"stbl", &stbl));
        let mdia = [full(b"mdhd", 0, &words(&[0, 0, 1000, 0, 0])), full(b"hdlr", 0, &[0, 0, 0, 0, b'v', b'i', b'd', b'e']), minf].concat();
        let trak = [full(b"tkhd", 0, &words(&[0, 0, 1])), atom(b"mdia", &mdia)].concat();
        let moov = atom(b"moov", &[full(b"mvhd", 0, &words(&[0, 0, 1000, 0])), atom(b"trak", &trak)].concat());
        let traf = [atom(b"tfhd", &[vec![0, 2, 0, 0], words(&[1])].concat()), atom(b"trun", &[vec![0, 0, 0, 0], words(&[0xFFFF_FFFF])].concat())].concat();
        let file = [atom(b"ftyp", b"isom"), moov, atom(b"moof", &atom(b"traf", &traf))].concat();
        assert!(read(&file).is_err());
    }

    /// Many chunks and many sample-per-chunk runs are read in step, not each chunk's run looked up from the end.
    #[test]
    fn sample_runs_are_read_in_step_with_the_chunks() {
        let n = 20_000u32;
        let stco = full(b"stco", 0, &[words(&[n]), (0..n).flat_map(|i| (i * 10).to_be_bytes()).collect()].concat());
        let stsc = full(b"stsc", 0, &[words(&[n]), (0..n).flat_map(|i| [(i + 1).to_be_bytes(), 1u32.to_be_bytes(), 1u32.to_be_bytes()].concat()).collect()].concat());
        let stbl = [full(b"stsz", 0, &words(&[1, n])), stco, stsc].concat();
        let s = samples_of(&stbl).unwrap();
        assert_eq!(s.len(), n as usize);
        assert_eq!((s[0].offset, s[n as usize - 1].offset), (0, u64::from(n - 1) * 10), "each chunk's one sample");
    }

    #[test]
    fn a_fragmented_files_samples_come_from_its_fragments_with_the_movies_defaults() {
        // A video track (id 1) with empty tables, its fragments' defaults 10 long, 4 bytes, not sync
        let stbl = [full(b"stsd", 0, &words(&[0])), full(b"stsz", 0, &words(&[0, 0])), full(b"stco", 0, &words(&[0]))].concat();
        let minf = atom(b"minf", &atom(b"stbl", &stbl));
        let mdia = [full(b"mdhd", 0, &words(&[0, 0, 1000, 0, 0])), full(b"hdlr", 0, &[0, 0, 0, 0, b'v', b'i', b'd', b'e']), minf].concat();
        let trak = [full(b"tkhd", 0, &words(&[0, 0, 1])), atom(b"mdia", &mdia)].concat();
        let mvex = atom(b"mvex", &full(b"trex", 0, &words(&[1, 1, 10, 4, 0x0101_0000])));
        let moov = atom(b"moov", &[full(b"mvhd", 0, &words(&[0, 0, 1000, 0])), atom(b"trak", &trak), mvex].concat());
        let mut file = [atom(b"ftyp", b"isom"), moov].concat();
        // A fragment: offsets from its own start, a decode time of 100, two samples, the first sync, the second 6
        // bytes and shown 2 later (version 1: signed)
        let fragment = |time: u32| {
            let tfhd = [vec![0, 2, 0, 0], words(&[1])].concat();
            let trun_body = |offset: u32| [vec![1, 0, 0x0a, 0x05], words(&[2, offset, 0x0200_0000, 4, 0, 6, 2])].concat();
            let make = |offset: u32| {
                let traf = [atom(b"tfhd", &tfhd), full(b"tfdt", 0, &words(&[time])), atom(b"trun", &trun_body(offset))].concat();
                atom(b"moof", &atom(b"traf", &traf))
            };
            let moof_len = make(0).len() as u32;
            [make(moof_len + 8), atom(b"mdat", &[7u8; 10])].concat()
        };
        let first_at = file.len() as u64;
        file.extend(fragment(100));
        let second_at = file.len() as u64;
        file.extend(fragment(120));
        let movie = read(&file).unwrap();
        let track = movie.first(Kind::Video).unwrap();
        let moof_len = (second_at - first_at) - 18;
        let at = |frag: u64, i: u64| frag + moof_len + 8 + i;
        assert_eq!(
            track.samples,
            [
                Sample { offset: at(first_at, 0), size: 4, time: 100, duration: 10, composition: 0, sync: true },
                Sample { offset: at(first_at, 4), size: 6, time: 110, duration: 10, composition: 2, sync: false },
                Sample { offset: at(second_at, 0), size: 4, time: 120, duration: 10, composition: 0, sync: true },
                Sample { offset: at(second_at, 4), size: 6, time: 130, duration: 10, composition: 2, sync: false },
            ]
        );
        assert_eq!(sample_data(&file, &track.samples[3]), Some(&[7u8; 6][..]));
        assert_eq!(track.duration, 140);
    }

    #[test]
    fn es_descriptors_give_their_codec_and_setup() {
        // ES_ID 1, no flags; a decoder config for AAC (0x40) holding a two-byte AudioSpecificConfig; an SL config
        let mut esds = vec![0, 0, 0, 0, 3, 0x80, 0x80, 0x80, 25, 0, 1, 0];
        esds.extend([4, 17, 0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 2, 0x12, 0x10]);
        esds.extend([6, 1, 2]);
        assert_eq!(es_descriptor(&esds), Some(EsDescriptor { object_type: 0x40, specific: vec![0x12, 0x10] }));
        assert_eq!(es_descriptor(&esds[..10]), None);
    }

    #[test]
    fn damage_is_an_error_not_a_panic() {
        assert_eq!(read(b"RIFF\0\0\0\0WAVE"), Err(Mp4Error::NotMp4));
        assert_eq!(read(&atom(b"ftyp", b"isom\0\0\0\0")), Err(Mp4Error::NoMovie));
        // A table claiming more entries than it holds
        let stbl = [full(b"stsz", 0, &words(&[0, 1_000_000])), full(b"stco", 0, &words(&[0]))].concat();
        assert!(matches!(samples_of(&stbl), Err(Mp4Error::Corrupt(_))));
        // A box claiming to be longer than its file
        let mut moov = atom(b"ftyp", b"isom");
        moov.extend(atom(b"moov", &atom(b"trak", &[])));
        moov.truncate(moov.len() - 2);
        assert!(read(&moov).is_err());
    }

    /// A file that counts the bytes read from it.
    struct Counted(std::io::Cursor<Vec<u8>>, usize);

    impl std::io::Read for Counted {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            let n = std::io::Read::read(&mut self.0, into)?;
            self.1 += n;
            Ok(n)
        }
    }

    impl std::io::Seek for Counted {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            std::io::Seek::seek(&mut self.0, to)
        }
    }

    /// A file on disk reads as it does in memory, whole, cut short, fragmented or not; and its sound and pictures
    /// aren't read, only where they are.
    #[test]
    fn a_file_on_disk_reads_as_in_memory_without_its_samples() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
        let mut count = 0;
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let bytes = std::fs::read(entry.path()).unwrap();
            if bytes.get(4..8) != Some(b"ftyp") {
                continue;
            }
            count += 1;
            for len in [bytes.len(), bytes.len() / 2, 100, 9, 0] {
                let part = &bytes[..len.min(bytes.len())];
                assert_eq!(read_from(&mut std::io::Cursor::new(part)), read(part), "{:?} at {len}", entry.path());
            }
            let mut file = Counted(std::io::Cursor::new(bytes.clone()), 0);
            read_from(&mut file).unwrap();
            let samples: usize = atoms(&bytes).unwrap().iter().filter(|a| &a.kind == b"mdat").map(|a| a.body.len()).sum();
            assert!(samples > 0 && file.1 <= bytes.len() - samples + 8, "{:?}: {} of {} bytes read", entry.path(), file.1, bytes.len());
        }
        assert!(count > 1);
        // A box with a 64-bit size, as a file past 4 GB has
        let mut large = std::fs::read(format!("{dir}/vp9.mp4")).unwrap();
        large.extend([&1u32.to_be_bytes()[..], b"mdat", &20u64.to_be_bytes(), &[0; 4]].concat());
        assert_eq!(read_from(&mut std::io::Cursor::new(&large)), read(&large));
        assert!(read(&large).is_ok());
    }
}
