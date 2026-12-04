//! MP4 and QuickTime (MOV) files (ISO base media, ISO/IEC 14496-12) read into their tracks: each track's kind, codec
//! and codec configuration, its timescale, and every sample's place in the file, size, time and whether it's a sync
//! sample, from the sample tables (`stts`, `ctts`, `stsc`, `stsz`/`stz2`, `stco`/`co64`, `stss`). What a sample holds
//! is its codec's (FLAC, AAC, Opus, H.264, ...). Fragmented files (`moof`) aren't read yet.

use std::fmt;

/// Why an MP4 file couldn't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mp4Error {
    /// No `ftyp`, `moov` or other top-level box at its start.
    NotMp4,
    /// The file has no `moov` (it's fragmented, or cut off before it).
    NoMovie,
    /// A box runs past its parent, or a table holds more than its box.
    Corrupt(&'static str),
}

impl fmt::Display for Mp4Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mp4Error::NotMp4 => write!(f, "This isn't an MP4 or QuickTime file."),
            Mp4Error::NoMovie => write!(f, "The MP4 file has no movie box (it's fragmented, or cut off)."),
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
        out.push(Atom { kind, body: &data[at + header..at + size] });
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

/// Reads an MP4 or QuickTime file's tracks.
pub fn read(data: &[u8]) -> Result<Movie> {
    let top = atoms(data).map_err(|_| Mp4Error::NotMp4)?;
    let known: [&[u8; 4]; 8] = [b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot", b"uuid"];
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
    for trak in atoms(moov)?.into_iter().filter(|a| &a.kind == b"trak") {
        if let Some(track) = read_track(trak.body)? {
            tracks.push(track);
        }
    }
    Ok(Movie { brand, timescale, duration, tracks })
}

/// One `trak`, or `None` when it has no media.
fn read_track(trak: &[u8]) -> Result<Option<Track>> {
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
    let mut track = Track { id, kind, codec: [0; 4], config: None, timescale, duration, sample_rate: 0.0, channels: 0, width: 0, height: 0, samples: Vec::new() };
    if let Some(stsd) = child(stbl, b"stsd")? {
        read_entry(&mut track, stsd)?;
    }
    track.samples = samples(stbl)?;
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
    // (A sample entry may end with padding that isn't a box)
    let Ok(found) = atoms(children) else { return Ok(None) };
    for a in &found {
        if CONFIGS.contains(&&a.kind) {
            return Ok(Some((a.kind, a.body.to_vec())));
        }
    }
    for a in found.iter().filter(|a| &a.kind == b"wave") {
        if let Some(found) = config(a.body)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Every sample of a track, from its sample tables.
fn samples(stbl: &[u8]) -> Result<Vec<Sample>> {
    // Sizes: one for every sample, or each its own
    let sizes: Vec<u32> = if let Some(stsz) = child(stbl, b"stsz")? {
        let mut r = Read::new(stsz);
        r.version()?;
        let fixed = r.u32()?;
        if fixed != 0 {
            let n = r.u32()? as usize;
            if n > stsz.len().saturating_mul(1024) + (1 << 24) {
                return Err(Mp4Error::Corrupt("the sample count is out of reach"));
            }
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
        let n = r.u32()? as usize;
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
    let mut out = Vec::with_capacity(n);
    let mut sample = 0;
    'chunks: for (c, &start) in chunks.iter().enumerate() {
        let per = runs.iter().rev().find(|(first, _)| *first <= c).map_or(0, |(_, per)| *per);
        let mut offset = start;
        for _ in 0..per {
            if sample == n {
                break 'chunks;
            }
            out.push(Sample { offset, size: sizes[sample], time: 0, duration: 0, composition: 0, sync: true });
            offset += u64::from(sizes[sample]);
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
                time += u64::from(delta);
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

/// A FLAC track (its `dfLa`: a full box of FLAC's metadata blocks, then a FLAC frame per sample) as a native FLAC
/// stream, for `fabric_flac` to decode.
pub fn flac_stream(data: &[u8], track: &Track) -> Option<Vec<u8>> {
    let dfla = track.config_of(b"dfLa")?;
    let mut out = b"fLaC".to_vec();
    out.extend_from_slice(dfla.get(4..)?);
    for s in &track.samples {
        out.extend_from_slice(sample_data(data, s)?);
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
        let s = samples(&stbl).unwrap();
        assert_eq!(s.iter().map(|s| (s.offset, s.size)).collect::<Vec<_>>(), [(100, 1), (101, 2), (103, 3), (500, 4), (504, 5)]);
        assert_eq!(s.iter().map(|s| (s.time, s.duration)).collect::<Vec<_>>(), [(0, 10), (10, 10), (20, 10), (30, 20), (50, 20)]);
        assert_eq!(s.iter().map(|s| s.composition).collect::<Vec<_>>(), [0, 7, 0, -1, 0]);
        assert_eq!(s.iter().map(|s| s.sync).collect::<Vec<_>>(), [true, false, false, true, false]);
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
        assert!(matches!(samples(&stbl), Err(Mp4Error::Corrupt(_))));
        // A box claiming to be longer than its file
        let mut moov = atom(b"ftyp", b"isom");
        moov.extend(atom(b"moov", &atom(b"trak", &[])));
        moov.truncate(moov.len() - 2);
        assert!(read(&moov).is_err());
    }
}
