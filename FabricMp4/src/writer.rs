//! Writing MP4 files (ISO base media, ISO/IEC 14496-12) of H.264 video and AAC sound, as a recorder makes them: the
//! samples go straight to the file's `mdat` as they come, and only their sizes and times are kept, so an hour of video
//! takes a few megabytes of memory, not gigabytes. The movie box (`moov`), with the sample tables that say where each
//! sample is, is written once every sample is: after `mdat`, or before it ("fast start", for players that read a file
//! as it downloads), by copying the file once more behind it. A track may be added at any time before its first
//! sample, so a soundtrack mixed and encoded once the video is done is added at the end.
//!
//! Samples are written in presentation order (no B-frames, so no `ctts`); consecutive samples of a track make one
//! chunk, of up to a second, which keeps the chunk tables small.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The movie's own timescale (`mvhd`, `tkhd`, `elst`): milliseconds.
const MOVIE_TIMESCALE: u32 = 1000;

/// How a video's colours are to be read (`colr` of type `nclx`), as ITU-T H.273 numbers them: BT.709 is primaries 1,
/// transfer 1, matrix 1, not full range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colour {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    /// Whether the samples use every value (0-255), not studio range (16-235).
    pub full_range: bool,
}

impl Colour {
    /// BT.709 at studio range, what HD video is.
    pub const BT709: Colour = Colour { primaries: 1, transfer: 1, matrix: 1, full_range: false };
}

/// An H.264 video track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoTrack {
    /// Its size in pixels.
    pub width: u32,
    pub height: u32,
    /// Units of time per second, for its samples' durations.
    pub timescale: u32,
    /// Its `avcC` box's contents (AVCDecoderConfigurationRecord: the profile, and the SPS and PPS); samples are NAL
    /// units each after a 4-byte length.
    pub avcc: Vec<u8>,
    /// How its colours are to be read, when it says.
    pub colour: Option<Colour>,
}

/// An AAC sound track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioTrack {
    /// Samples per second (the track's timescale), and channels.
    pub sample_rate: u32,
    pub channels: u16,
    /// The AudioSpecificConfig, for the `esds` box.
    pub config: Vec<u8>,
    /// How many samples at the start are the encoder's delay, not sound: the edit list starts the track after them.
    pub priming: u32,
    /// Bits per second, as the encoder was asked for.
    pub bit_rate: u32,
}

/// What a track carries.
#[derive(Clone, Debug)]
enum Media {
    Video(VideoTrack),
    Audio(AudioTrack),
}

/// A track's setup and what's kept of its samples for the sample tables.
#[derive(Clone, Debug)]
struct Track {
    media: Media,
    timescale: u32,
    /// Each sample's size (`stsz`).
    sizes: Vec<u32>,
    /// Runs of samples of the same duration (`stts`): how many, and how long.
    times: Vec<(u32, u32)>,
    /// Sync samples, counted from 1 (`stss`).
    keys: Vec<u32>,
    /// Each chunk's place in the file (as written, `mdat` after `ftyp`), and how many samples it holds.
    chunks: Vec<(u64, u32)>,
    /// How long the last chunk lasts so far, in the track's timescale.
    chunk_duration: u64,
    /// The track's length, in its timescale.
    duration: u64,
}

/// Writes an MP4 file: [`Mp4Writer::create`], a track added before its first sample, the samples, then
/// [`Mp4Writer::finish`] (without it the file has no movie box, and won't play).
pub struct Mp4Writer {
    file: BufWriter<File>,
    path: PathBuf,
    /// Where `mdat`'s header starts, and where the next sample goes.
    mdat: u64,
    at: u64,
    tracks: Vec<Track>,
    /// The track the last sample was of, whose chunk the next sample of it joins.
    last: Option<usize>,
}

/// A box of `kind` around `body`.
fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

/// A full box: its version and flags, then `body`.
fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(body.len() + 4);
    b.push(version);
    b.extend_from_slice(&flags.to_be_bytes()[1..]);
    b.extend_from_slice(body);
    atom(kind, &b)
}

/// Big-endian writes into a box's body.
trait Put {
    fn u8(&mut self, v: u8) -> &mut Self;
    fn u16(&mut self, v: u16) -> &mut Self;
    fn u32(&mut self, v: u32) -> &mut Self;
    fn u64(&mut self, v: u64) -> &mut Self;
    fn zeros(&mut self, n: usize) -> &mut Self;
}

impl Put for Vec<u8> {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.push(v);
        self
    }

    fn u16(&mut self, v: u16) -> &mut Self {
        self.extend_from_slice(&v.to_be_bytes());
        self
    }

    fn u32(&mut self, v: u32) -> &mut Self {
        self.extend_from_slice(&v.to_be_bytes());
        self
    }

    fn u64(&mut self, v: u64) -> &mut Self {
        self.extend_from_slice(&v.to_be_bytes());
        self
    }

    fn zeros(&mut self, n: usize) -> &mut Self {
        self.resize(self.len() + n, 0);
        self
    }
}

/// The identity matrix `mvhd` and `tkhd` place the picture with.
const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// `ftyp`: an ISO file (`isom`), with H.264 (`avc1`) and MPEG-4 (`mp41`) players welcome.
fn ftyp() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"isom");
    b.u32(0x200);
    for brand in [b"isom", b"iso2", b"avc1", b"mp41"] {
        b.extend_from_slice(brand);
    }
    atom(b"ftyp", &b)
}

/// `length` in `from` units of time per second, as `to` per second (rounded to the nearest).
fn rescale(length: u64, from: u32, to: u32) -> u64 {
    let scaled = (u128::from(length) * u128::from(to) + u128::from(from.max(1)) / 2) / u128::from(from.max(1));
    scaled.min(u128::from(u64::MAX)) as u64
}

/// An MPEG-4 Systems descriptor: its tag, its size in four bytes of seven bits (as most writers give it), its body.
fn descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
    let n = body.len() as u32;
    let mut out = vec![tag, 0x80 | (n >> 21) as u8 & 0x7f, 0x80 | (n >> 14) as u8 & 0x7f, 0x80 | (n >> 7) as u8 & 0x7f, n as u8 & 0x7f];
    out.extend_from_slice(body);
    out
}

impl Track {
    fn new(media: Media, timescale: u32) -> Self {
        Track { media, timescale: timescale.max(1), sizes: Vec::new(), times: Vec::new(), keys: Vec::new(), chunks: Vec::new(), chunk_duration: 0, duration: 0 }
    }

    /// Its length in the movie's timescale, as shown: for sound, without its priming.
    fn shown(&self) -> u64 {
        let skipped = match &self.media {
            Media::Audio(a) => u64::from(a.priming),
            Media::Video(_) => 0,
        };
        rescale(self.duration.saturating_sub(skipped), self.timescale, MOVIE_TIMESCALE)
    }

    /// The `trak` box, its chunks moved `shift` bytes later in the file.
    fn trak(&self, id: u32, shift: u64) -> Vec<u8> {
        let shown = self.shown();
        let (width, height, volume) = match &self.media {
            Media::Video(v) => (v.width, v.height, 0),
            Media::Audio(_) => (0, 0, 0x0100),
        };
        // Track header: enabled and in the movie
        let wide = shown > u64::from(u32::MAX);
        let mut b = Vec::new();
        if wide {
            b.u64(0).u64(0).u32(id).u32(0).u64(shown);
        } else {
            b.u32(0).u32(0).u32(id).u32(0).u32(shown as u32);
        }
        b.zeros(8).u16(0).u16(0).u16(volume).u16(0);
        MATRIX.iter().for_each(|m| {
            b.u32(*m);
        });
        b.u32(width << 16).u32(height << 16);
        let mut trak = full(b"tkhd", u8::from(wide), 3, &b);
        // Sound starts after its encoder's delay
        if let Media::Audio(a) = &self.media {
            let mut e = Vec::new();
            let wide = shown > u64::from(u32::MAX);
            e.u32(1);
            if wide {
                e.u64(shown).u64(u64::from(a.priming));
            } else {
                e.u32(shown as u32).u32(a.priming);
            }
            e.u16(1).u16(0);
            trak.extend(atom(b"edts", &full(b"elst", u8::from(wide), 0, &e)));
        }
        trak.extend(atom(b"mdia", &self.mdia(shift)));
        atom(b"trak", &trak)
    }

    fn mdia(&self, shift: u64) -> Vec<u8> {
        // Media header: the track's timescale and length, its language undetermined ("und")
        let wide = self.duration > u64::from(u32::MAX);
        let mut b = Vec::new();
        if wide {
            b.u64(0).u64(0).u32(self.timescale).u64(self.duration);
        } else {
            b.u32(0).u32(0).u32(self.timescale).u32(self.duration as u32);
        }
        b.u16(0x55C4).u16(0);
        let mut mdia = full(b"mdhd", u8::from(wide), 0, &b);
        let (handler, name, header) = match &self.media {
            Media::Video(_) => (b"vide", &b"VideoHandler\0"[..], full(b"vmhd", 0, 1, &[0; 8])),
            Media::Audio(_) => (b"soun", &b"SoundHandler\0"[..], full(b"smhd", 0, 0, &[0; 4])),
        };
        let mut h = Vec::new();
        h.u32(0).extend_from_slice(handler);
        h.zeros(12).extend_from_slice(name);
        mdia.extend(full(b"hdlr", 0, 0, &h));
        // The samples are in this file (a `url ` with flag 1)
        let dinf = atom(b"dinf", &full(b"dref", 0, 0, &[vec![0, 0, 0, 1], full(b"url ", 0, 1, &[])].concat()));
        let minf = [header, dinf, atom(b"stbl", &self.stbl(shift))].concat();
        mdia.extend(atom(b"minf", &minf));
        mdia
    }

    /// The sample entry (`avc1` or `mp4a`), with its configuration.
    fn entry(&self) -> Vec<u8> {
        let mut b = Vec::new();
        // (Six reserved bytes and the data reference index)
        b.zeros(6).u16(1);
        match &self.media {
            Media::Video(v) => {
                b.zeros(16).u16(v.width.min(0xFFFF) as u16).u16(v.height.min(0xFFFF) as u16);
                // 72 dpi, one frame a sample, no compressor name, 24-bit colour
                b.u32(0x0048_0000).u32(0x0048_0000).u32(0).u16(1).zeros(32).u16(0x18).u16(0xFFFF);
                b.extend(atom(b"avcC", &v.avcc));
                if let Some(c) = v.colour {
                    let mut colr = b"nclx".to_vec();
                    colr.u16(c.primaries).u16(c.transfer).u16(c.matrix).u8(if c.full_range { 0x80 } else { 0 });
                    b.extend(atom(b"colr", &colr));
                }
                // Square pixels
                b.extend(atom(b"pasp", &[0, 0, 0, 1, 0, 0, 0, 1]));
                atom(b"avc1", &b)
            }
            Media::Audio(a) => {
                // Version 0: channels, 16 bits, the rate as 16.16 (which can't say more than 65535: the AAC
                // configuration says the rate players use)
                b.u16(0).zeros(6).u16(a.channels).u16(16).u16(0).u16(0).u32(a.sample_rate.min(0xFFFF) << 16);
                // ES descriptor: ES_ID 0, no flags; a decoder config for AAC (0x40), a sound stream (5), its biggest
                // sample and its bit rate, and its AudioSpecificConfig; an SL config of MP4's kind (2)
                let largest = self.sizes.iter().copied().max().unwrap_or(0);
                let mut config = Vec::new();
                config.u8(0x40).u8((5 << 2) | 1).u8((largest >> 16) as u8).u16(largest as u16).u32(a.bit_rate).u32(a.bit_rate);
                config.extend(descriptor(5, &a.config));
                let es = [vec![0, 0, 0], descriptor(4, &config), descriptor(6, &[2])].concat();
                b.extend(full(b"esds", 0, 0, &descriptor(3, &es)));
                atom(b"mp4a", &b)
            }
        }
    }

    /// The sample tables, its chunks moved `shift` bytes later in the file.
    fn stbl(&self, shift: u64) -> Vec<u8> {
        let mut stbl = full(b"stsd", 0, 0, &[vec![0, 0, 0, 1], self.entry()].concat());
        let mut b = Vec::with_capacity(4 + self.times.len() * 8);
        b.u32(self.times.len() as u32);
        self.times.iter().for_each(|(n, d)| {
            b.u32(*n).u32(*d);
        });
        stbl.extend(full(b"stts", 0, 0, &b));
        // Sync samples, when not every one is
        if matches!(self.media, Media::Video(_)) && self.keys.len() < self.sizes.len() {
            let mut b = Vec::with_capacity(4 + self.keys.len() * 4);
            b.u32(self.keys.len() as u32);
            self.keys.iter().for_each(|k| {
                b.u32(*k);
            });
            stbl.extend(full(b"stss", 0, 0, &b));
        }
        // Samples per chunk, in runs of chunks holding as many
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for (i, (_, n)) in self.chunks.iter().enumerate() {
            if runs.last().is_none_or(|(_, per)| per != n) {
                runs.push((i as u32 + 1, *n));
            }
        }
        let mut b = Vec::with_capacity(4 + runs.len() * 12);
        b.u32(runs.len() as u32);
        runs.iter().for_each(|(first, per)| {
            b.u32(*first).u32(*per).u32(1);
        });
        stbl.extend(full(b"stsc", 0, 0, &b));
        // Sizes: one for all, when they're all alike
        let mut b = Vec::new();
        match self.sizes.first() {
            Some(first) if self.sizes.iter().all(|s| s == first) => {
                b.u32(*first).u32(self.sizes.len() as u32);
            }
            _ => {
                b.reserve(8 + self.sizes.len() * 4);
                b.u32(0).u32(self.sizes.len() as u32);
                self.sizes.iter().for_each(|s| {
                    b.u32(*s);
                });
            }
        }
        stbl.extend(full(b"stsz", 0, 0, &b));
        // Chunk offsets: 32-bit while they all fit
        let wide = self.chunks.last().is_some_and(|(at, _)| at + shift > u64::from(u32::MAX));
        let mut b = Vec::with_capacity(4 + self.chunks.len() * if wide { 8 } else { 4 });
        b.u32(self.chunks.len() as u32);
        for (at, _) in &self.chunks {
            if wide {
                b.u64(at + shift);
            } else {
                b.u32((at + shift) as u32);
            }
        }
        stbl.extend(full(if wide { b"co64" } else { b"stco" }, 0, 0, &b));
        stbl
    }
}

impl Mp4Writer {
    /// Creates (or empties) the file at `path`: its `ftyp`, and the start of its `mdat` (a 64-bit one, for files past
    /// 4 GB).
    pub fn create(path: &Path) -> io::Result<Mp4Writer> {
        let mut file = BufWriter::with_capacity(1 << 20, File::create(path)?);
        let ftyp = ftyp();
        file.write_all(&ftyp)?;
        let mdat = ftyp.len() as u64;
        // (Its size is filled in by `finish`)
        file.write_all(&[0, 0, 0, 1, b'm', b'd', b'a', b't', 0, 0, 0, 0, 0, 0, 0, 0])?;
        Ok(Mp4Writer { file, path: path.to_path_buf(), mdat, at: mdat + 16, tracks: Vec::new(), last: None })
    }

    /// Adds an H.264 track, before its first sample (once the encoder's first frame gives its `avcC`); its index.
    pub fn add_video(&mut self, track: VideoTrack) -> usize {
        let timescale = track.timescale;
        self.tracks.push(Track::new(Media::Video(track), timescale));
        self.tracks.len() - 1
    }

    /// Adds an AAC track, before its first sample (it may be after every other track's: a soundtrack encoded once the
    /// video is done); its index. Its timescale is its sample rate.
    pub fn add_audio(&mut self, track: AudioTrack) -> usize {
        let timescale = track.sample_rate;
        self.tracks.push(Track::new(Media::Audio(track), timescale));
        self.tracks.len() - 1
    }

    /// Writes one sample of the track at `index`: a frame of video (its NAL units, each after a 4-byte length) or of
    /// AAC (1024 samples long), lasting `duration` in the track's timescale; `key` when decoding can start there.
    /// Samples come in the order they're shown.
    pub fn write(&mut self, index: usize, data: &[u8], duration: u32, key: bool) -> io::Result<()> {
        let size = u32::try_from(data.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "an MP4 sample can't be 4 GB or more"))?;
        let at = self.at;
        let continues = self.last == Some(index);
        let track = self.tracks.get_mut(index).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no MP4 track has that index"))?;
        self.file.write_all(data)?;
        // A new chunk when another track's sample came between, or this one's chunk has a second in it
        let chunk = track.chunks.last_mut().filter(|_| continues && track.chunk_duration < u64::from(track.timescale));
        match chunk {
            Some((_, n)) => *n += 1,
            None => {
                track.chunks.push((at, 1));
                track.chunk_duration = 0;
            }
        }
        track.chunk_duration += u64::from(duration);
        track.sizes.push(size);
        if key {
            track.keys.push(track.sizes.len() as u32);
        }
        match track.times.last_mut() {
            Some((n, d)) if *d == duration => *n += 1,
            _ => track.times.push((1, duration)),
        }
        track.duration += u64::from(duration);
        self.at += u64::from(size);
        self.last = Some(index);
        Ok(())
    }

    /// The `moov` box, the samples' chunks moved `shift` bytes later than written.
    fn moov(&self, shift: u64) -> Vec<u8> {
        let duration = self.tracks.iter().map(Track::shown).max().unwrap_or(0);
        let wide = duration > u64::from(u32::MAX);
        let mut b = Vec::new();
        if wide {
            b.u64(0).u64(0).u32(MOVIE_TIMESCALE).u64(duration);
        } else {
            b.u32(0).u32(0).u32(MOVIE_TIMESCALE).u32(duration as u32);
        }
        // Normal rate and volume
        b.u32(0x0001_0000).u16(0x0100).zeros(10);
        MATRIX.iter().for_each(|m| {
            b.u32(*m);
        });
        b.zeros(24).u32(self.tracks.len() as u32 + 1);
        let mut moov = full(b"mvhd", u8::from(wide), 0, &b);
        for (i, track) in self.tracks.iter().enumerate() {
            moov.extend(track.trak(i as u32 + 1, shift));
        }
        atom(b"moov", &moov)
    }

    /// Ends the file: `mdat`'s size, then the movie box after it; with `faststart`, the file is copied (beside it, then
    /// renamed over it) with the movie box before `mdat`, for players that start before they have all of it.
    pub fn finish(self, faststart: bool) -> io::Result<()> {
        let (mdat, end) = (self.mdat, self.at);
        // The movie box before `mdat` moves every chunk by its size, which may need 64-bit offsets, which make it
        // bigger: settled in a step or two
        let mut moov = self.moov(0);
        if faststart {
            loop {
                let next = self.moov(moov.len() as u64);
                let settled = next.len() == moov.len();
                moov = next;
                if settled {
                    break;
                }
            }
        }
        let path = self.path;
        let mut file = self.file.into_inner().map_err(|e| e.into_error())?;
        file.seek(SeekFrom::Start(mdat + 8))?;
        file.write_all(&(end - mdat).to_be_bytes())?;
        if !faststart {
            file.seek(SeekFrom::Start(end))?;
            file.write_all(&moov)?;
            return file.sync_all();
        }
        file.sync_all()?;
        drop(file);
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".faststart");
        let temp = path.with_file_name(name);
        let copied = (|| {
            let mut out = File::create(&temp)?;
            out.write_all(&[ftyp(), moov].concat())?;
            // `mdat` as it is, streamed (files are gigabytes)
            let mut from = File::open(&path)?;
            from.seek(SeekFrom::Start(mdat))?;
            if io::copy(&mut from.take(end - mdat), &mut out)? != end - mdat {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the MP4 file's samples were cut short"));
            }
            out.sync_all()
        })();
        if let Err(e) = copied.and_then(|_| fs::rename(&temp, &path)) {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, es_descriptor, read, sample_data};
    use std::process::Command;

    /// A folder for one test's files, under the workspace (not `/tmp`, which is memory), emptied first.
    fn folder(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../mp4-test").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The kinds of a file's top-level boxes, in order.
    fn top_boxes(data: &[u8]) -> Vec<[u8; 4]> {
        let (mut out, mut at) = (Vec::new(), 0usize);
        while at + 8 <= data.len() {
            let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as u64;
            let size = if size == 1 { u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap()) } else { size };
            out.push(data[at + 4..at + 8].try_into().unwrap());
            at += size as usize;
        }
        assert_eq!(at, data.len(), "the boxes fill the file");
        out
    }

    /// An `avcC` of one SPS (High profile, level 3.1) and one PPS.
    const AVCC: [u8; 17] = [1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 4, 0x67, 0x64, 0, 0x1F, 1, 0, 2, 0x68, 0xEE];

    /// Video and sound written, with the sound's track added after every video sample, read back by the crate's own
    /// reader: the same tracks, codecs, configurations, times, sync samples and bytes, the movie box where it was asked
    /// for.
    #[test]
    fn writer_round_trips_through_the_reader() {
        let dir = folder("round_trip");
        for faststart in [false, true] {
            let path = dir.join(format!("faststart_{faststart}.mp4"));
            let mut w = Mp4Writer::create(&path).unwrap();
            let v = w.add_video(VideoTrack { width: 64, height: 48, timescale: 600, avcc: AVCC.to_vec(), colour: Some(Colour::BT709) });
            // Six frames of 10 frames a second, sync every third, sizes and bytes all different
            let frames: Vec<Vec<u8>> = (0..6u8).map(|i| vec![i + 1; 5 + usize::from(i) * 3]).collect();
            for (i, f) in frames.iter().enumerate() {
                w.write(v, f, 60, i % 3 == 0).unwrap();
            }
            let a = w.add_audio(AudioTrack { sample_rate: 48_000, channels: 2, config: vec![0x11, 0x90], priming: 1024, bit_rate: 128_000 });
            let packets: Vec<Vec<u8>> = (0..4u8).map(|i| vec![0xA0 + i; 7 + usize::from(i)]).collect();
            for p in &packets {
                w.write(a, p, 1024, true).unwrap();
            }
            w.finish(faststart).unwrap();

            let data = fs::read(&path).unwrap();
            let order = top_boxes(&data);
            let expected: [[u8; 4]; 3] = if faststart { [*b"ftyp", *b"moov", *b"mdat"] } else { [*b"ftyp", *b"mdat", *b"moov"] };
            assert_eq!(order, expected, "faststart {faststart}: box order");
            assert!(!dir.join(format!("faststart_{faststart}.mp4.faststart")).exists(), "no copy left beside it");

            let movie = read(&data).unwrap();
            assert_eq!(movie.brand, Some(*b"isom"));
            assert_eq!(movie.timescale, 1000);
            assert_eq!(movie.tracks.len(), 2);
            let video = movie.first(Kind::Video).unwrap();
            assert_eq!((video.id, video.codec, video.width, video.height, video.timescale), (1, *b"avc1", 64, 48, 600));
            assert_eq!(video.config_of(b"avcC"), Some(&AVCC[..]));
            assert_eq!((video.duration, video.start), (360, 0));
            assert_eq!(video.samples.iter().map(|s| (s.time, s.duration, s.sync)).collect::<Vec<_>>(), (0..6).map(|i| (i * 60, 60, i % 3 == 0)).collect::<Vec<_>>());
            for (s, f) in video.samples.iter().zip(&frames) {
                assert_eq!(sample_data(&data, s), Some(&f[..]), "faststart {faststart}: a frame's bytes");
            }
            // The frames are one chunk, back to back
            assert!(video.samples.windows(2).all(|w| w[1].offset == w[0].offset + u64::from(w[0].size)));

            let audio = movie.first(Kind::Audio).unwrap();
            assert_eq!((audio.id, audio.codec, audio.channels, audio.sample_rate, audio.timescale), (2, *b"mp4a", 2, 48_000.0, 48_000));
            let es = es_descriptor(audio.config_of(b"esds").unwrap()).unwrap();
            assert_eq!((es.object_type, es.specific), (0x40, vec![0x11, 0x90]));
            assert_eq!((audio.start, audio.shown), (1024, Some(64)), "the priming left off by the edit list: 3072 samples shown, 64 ms");
            assert_eq!(audio.samples.iter().map(|s| (s.time, s.size, s.sync)).collect::<Vec<_>>(), (0..4).map(|i| (i as u64 * 1024, 7 + i, true)).collect::<Vec<_>>());
            for (s, p) in audio.samples.iter().zip(&packets) {
                assert_eq!(sample_data(&data, s), Some(&p[..]), "faststart {faststart}: a packet's bytes");
            }
            assert_eq!(audio.samples[0].offset, video.samples[5].offset + u64::from(video.samples[5].size), "sound follows the video");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Lengths past what 32 bits hold (hours at a fine timescale) are written as version 1 boxes, not cut short.
    #[test]
    fn writer_gives_long_tracks_64_bit_lengths() {
        let dir = folder("long");
        let path = dir.join("long.mp4");
        let mut w = Mp4Writer::create(&path).unwrap();
        let v = w.add_video(VideoTrack { width: 16, height: 16, timescale: 1_000_000, avcc: AVCC.to_vec(), colour: None });
        for i in 0..3u8 {
            w.write(v, &[i; 4], u32::MAX, i == 0).unwrap();
        }
        w.finish(true).unwrap();
        let movie = read(&fs::read(&path).unwrap()).unwrap();
        let track = &movie.tracks[0];
        assert_eq!(track.duration, 3 * u64::from(u32::MAX));
        assert_eq!(track.samples.last().unwrap().time, 2 * u64::from(u32::MAX));
        assert_eq!(movie.duration, rescale(3 * u64::from(u32::MAX), 1_000_000, 1000));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// An Annex B stream's NAL units (after their start codes).
    fn nal_units(data: &[u8]) -> Vec<&[u8]> {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= data.len() {
            if data[i..i + 3] == [0, 0, 1] {
                starts.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        let mut out = Vec::new();
        for (n, &s) in starts.iter().enumerate() {
            let mut end = starts.get(n + 1).map_or(data.len(), |next| next - 3);
            // (A four-byte start code's leading zero, and trailing zeros, belong to neither)
            while end > s && data[end - 1] == 0 {
                end -= 1;
            }
            out.push(&data[s..end]);
        }
        out
    }

    /// An Annex B H.264 stream as an `avcC` and access units (NAL units each after a 4-byte length, without SPS, PPS
    /// or delimiters), each with whether it's an IDR.
    fn h264_samples(data: &[u8]) -> (Vec<u8>, Vec<(Vec<u8>, bool)>) {
        let (mut sps, mut pps) = (None, None);
        let mut units: Vec<(Vec<u8>, bool)> = Vec::new();
        let mut current: Option<(Vec<u8>, bool, bool)> = None;
        for nal in nal_units(data) {
            let kind = nal[0] & 0x1f;
            let vcl = kind == 1 || kind == 5;
            // A new access unit: a slice that's its picture's first (first_mb_in_slice 0), or anything else after a slice
            let starts = if vcl { nal.get(1).is_some_and(|b| b & 0x80 != 0) } else { matches!(kind, 6..=9) };
            if starts && current.as_ref().is_some_and(|c| c.2) {
                let (bytes, key, _) = current.take().unwrap();
                units.push((bytes, key));
            }
            match kind {
                7 => sps = Some(nal.to_vec()),
                8 => pps = Some(nal.to_vec()),
                9 => {}
                _ => {
                    let c = current.get_or_insert((Vec::new(), false, false));
                    c.0.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    c.0.extend_from_slice(nal);
                    c.1 |= kind == 5;
                    c.2 |= vcl;
                }
            }
        }
        if let Some((bytes, key, _)) = current {
            units.push((bytes, key));
        }
        let (sps, pps) = (sps.unwrap(), pps.unwrap());
        let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
        avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&sps);
        avcc.push(1);
        avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&pps);
        (avcc, units)
    }

    /// An ADTS stream as its AudioSpecificConfig, sample rate, channels and raw AAC frames.
    fn adts_frames(data: &[u8]) -> (Vec<u8>, u32, u16, Vec<Vec<u8>>) {
        const RATES: [u32; 13] = [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350];
        let (mut at, mut frames, mut asc) = (0usize, Vec::new(), None);
        while at + 7 <= data.len() {
            let h = &data[at..];
            assert_eq!((h[0], h[1] & 0xF6), (0xFF, 0xF0), "an ADTS sync word");
            let header = if h[1] & 1 == 1 { 7 } else { 9 };
            let length = (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
            let (object, rate, channels) = ((h[2] >> 6) + 1, (h[2] >> 2) & 0xF, ((h[2] & 1) << 2) | (h[3] >> 6));
            asc.get_or_insert((vec![(object << 3) | (rate >> 1), ((rate & 1) << 7) | (channels << 3)], RATES[usize::from(rate)], u16::from(channels)));
            frames.push(h[header..length].to_vec());
            at += length;
        }
        let (asc, rate, channels) = asc.unwrap();
        (asc, rate, channels, frames)
    }

    /// Whether `program` runs here.
    fn have(program: &str) -> bool {
        Command::new(program).arg("-version").output().is_ok_and(|o| o.status.success())
    }

    /// A real H.264 clip and AAC sound (encoded by ffmpeg to raw streams) written by [`Mp4Writer`] with fast start,
    /// then read by ffprobe and decoded by ffmpeg without a complaint and with every frame. Needs `ffmpeg` and
    /// `ffprobe` on the PATH, and skips (passes) without them.
    #[test]
    fn writer_files_play_in_ffmpeg() {
        if !have("ffmpeg") || !have("ffprobe") {
            eprintln!("ffmpeg or ffprobe isn't installed: skipped");
            return;
        }
        let dir = folder("ffmpeg");
        let (h264, aac, mp4) = (dir.join("clip.h264"), dir.join("clip.aac"), dir.join("clip.mp4"));
        let encode = |args: &[&str]| {
            let out = Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).output().unwrap();
            assert!(out.status.success(), "ffmpeg: {}", String::from_utf8_lossy(&out.stderr));
        };
        encode(&["-f", "lavfi", "-i", "testsrc=size=64x64:rate=10", "-frames:v", "10", "-c:v", "libx264", "-bf", "0", "-g", "5", "-pix_fmt", "yuv420p", "-f", "h264", h264.to_str().unwrap()]);
        encode(&["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=1", "-ac", "2", "-c:a", "aac", "-b:a", "128k", "-f", "adts", aac.to_str().unwrap()]);
        let (avcc, frames) = h264_samples(&fs::read(&h264).unwrap());
        assert_eq!(frames.len(), 10, "ten access units");
        let (asc, rate, channels, packets) = adts_frames(&fs::read(&aac).unwrap());

        let mut w = Mp4Writer::create(&mp4).unwrap();
        let v = w.add_video(VideoTrack { width: 64, height: 64, timescale: 10, avcc, colour: Some(Colour::BT709) });
        for (bytes, key) in &frames {
            w.write(v, bytes, 1, *key).unwrap();
        }
        let a = w.add_audio(AudioTrack { sample_rate: rate, channels, config: asc, priming: 1024, bit_rate: 128_000 });
        for p in &packets {
            w.write(a, p, 1024, true).unwrap();
        }
        w.finish(true).unwrap();

        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-count_frames", "-count_packets", "-show_entries", "stream=codec_name,nb_read_frames,nb_read_packets", "-of", "csv=p=0"])
            .arg(&mp4)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&probe.stderr);
        assert!(probe.status.success() && stderr.trim().is_empty(), "ffprobe: {stderr}");
        let streams = String::from_utf8_lossy(&probe.stdout).lines().map(str::to_string).collect::<Vec<_>>();
        assert_eq!(streams[0], "h264,10,10", "every video frame");
        assert!(streams[1].starts_with("aac,") && streams[1].ends_with(&format!(",{}", packets.len())), "every sound packet: {}", streams[1]);

        let decode = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&mp4).args(["-f", "null", "-"]).output().unwrap();
        let stderr = String::from_utf8_lossy(&decode.stderr);
        assert!(decode.status.success() && stderr.trim().is_empty(), "ffmpeg: {stderr}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
